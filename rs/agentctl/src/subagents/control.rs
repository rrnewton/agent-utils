//! Who controls whom in one registry: the registry's coordinator designation, and each agent's
//! `created_by` and `managed_by` edges.
//!
//! Control is one role-effective tree, and every consumer reads it rather than
//! re-deriving anything. The designated coordinator is its root and needs no grant; a creation
//! edge authorizes exactly the helper it created; every other real manager holds a current
//! explicit grant. A recorded edge nobody authorized reads as unclassified, and that lane rolls
//! up to the nearest manager who is real, so notices, the cap, display, and tab order can't
//! believe a nominal manager in different places. Parking puts a lane on the coordinator's
//! dated list, and a finished, departing, parked, declined, or revoked manager holds nothing.
//!
//! Edges name an agent generation by token, not by name: a renamed agent keeps its token, and a
//! revived one lists its earlier tokens in `former_tokens`, so an edge survives both. A token no
//! record answers to (the agent was stopped, or its name reused) is a stale edge, which control
//! decisions skip.

use std::os::unix::ffi::OsStrExt;

use agent_queue::identity::Ancestry;

use super::coordination::{Departures, Finished, ManagerRole, Parked, Unowned};
use super::*;

/// The registry file holding the coordinator designation.
pub(crate) const DESIGNATION_FILE: &str = "coordinator.json";
/// Schema of [`DESIGNATION_FILE`].
pub(crate) const DESIGNATION_SCHEMA: &str = "agentctl-coordinator/v1";
pub(super) const DESIGNATION_LOCK: &str = ".coordinator.lock";
pub(crate) const CREATED_BY: &str = "created_by";
pub(crate) const MANAGED_BY: &str = "managed_by";
/// Record key for the explicit pinned (persistent lane) flag (#917 chat-bang-commands).
pub(crate) const PINNED: &str = "pinned";
const FORMER_TOKENS: &str = "former_tokens";
/// A standing agent rests idle between requests by design, so `watch-agents` reports no
/// idle-without-verdict episode for it (#901 watch-standing-agents).
pub(crate) const STANDING: &str = "standing";
/// The Herdr tab viewing this agent, when it has no pane of its own: a
/// headless agent's `tail --follow` or console tab (#1225
/// workspace-goal-reconciler, Phase 1). Hygiene ranks that tab with the
/// agent; it is never the agent's pane.
pub(crate) const VIEWER_TAB: &str = "viewer_tab_id";
/// What the viewer tab runs: `console` (the paved view, #1879) or `tail`
/// (stale for a live headless agent; hygiene recreates it as console).
pub(crate) const VIEWER_KIND: &str = "viewer_kind";
/// When the recorded viewer tab was created (unix seconds, #1973): a tab this
/// young is never judged blank, because its console may still be starting.
pub(crate) const VIEWER_CREATED: &str = "viewer_created_at";
/// Grace for a just-created viewer tab before it may be judged blank (#1973).
pub(crate) const VIEWER_GRACE_SECONDS: f64 = crate::tabs::VIEWER_GRACE_SECONDS;
/// A one-line description of what the agent is for (#1342 agent-purpose-line):
/// display-only metadata recorded at start. Unlike `goal` it is never sent to
/// the harness as an instruction.
pub(crate) const PURPOSE: &str = "purpose";
/// Longest purpose line, in characters.
pub(crate) const PURPOSE_MAX_CHARS: usize = 200;

/// Validate a purpose the caller typed: nonempty, single line, bounded.
pub(crate) fn validated_purpose(text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.contains(['\n', '\r']) {
        return Err(fail("purpose must be a nonempty single line"));
    }
    if text.chars().count() > PURPOSE_MAX_CHARS {
        return Err(fail(format!(
            "purpose must be at most {PURPOSE_MAX_CHARS} characters"
        )));
    }
    Ok(text.to_owned())
}

/// A purpose taken from a stored source (a slot record, a brief): cleaned the
/// same way, but an unusable value yields `None` instead of an error, so the
/// next source is tried and a start never fails over a purpose.
pub(super) fn cleaned_purpose(text: &str) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    validated_purpose(&collapsed).ok().or_else(|| {
        let truncated: String = collapsed.chars().take(PURPOSE_MAX_CHARS).collect();
        validated_purpose(&truncated).ok()
    })
}

/// The first meaningful line of a brief: the first non-empty line that is not
/// a sender header or a bare fence, with heading/bullet markers stripped.
pub(crate) fn purpose_from_brief(brief: &str) -> Option<String> {
    for line in brief.lines() {
        let candidate = line.trim().trim_start_matches(['#', '-', '*', '>', ' ']);
        if candidate.is_empty() || candidate.starts_with("```") {
            continue;
        }
        if candidate.starts_with("[from ") {
            continue;
        }
        if let Some(purpose) = cleaned_purpose(candidate) {
            return Some(purpose);
        }
    }
    None
}

/// Choose the purpose recorded at start: an explicit `--purpose` wins, then
/// the slot's recorded purpose, then the brief's first meaningful line.
pub(crate) fn resolve_purpose(
    explicit: Option<&str>,
    slot: Option<&str>,
    brief: Option<&str>,
) -> Option<String> {
    if let Some(purpose) = explicit {
        return Some(purpose.to_owned());
    }
    if let Some(purpose) = slot.and_then(cleaned_purpose) {
        return Some(purpose);
    }
    brief.and_then(purpose_from_brief)
}
/// Earlier tokens a record keeps; older generations' edges are treated as stale.
const FORMER_TOKENS_MAX: usize = 32;
/// The edge was found by walking the caller's process ancestry to a pinned harness.
pub(crate) const PROOF_ANCESTRY: &str = "harness-ancestry";
/// The edge was named explicitly with `agentctl manage NAME --by MANAGER`.
pub(crate) const PROOF_ASSIGNED: &str = "assigned";
/// The remedy a journal refusal owes a copy no rerun can finish
/// (#3437 loser retirement). The routes that never ask the loser
/// judgement — tree writers, org decisions, stale-registration
/// retirement — can still name it conditionally, since the
/// sentence doesn't claim this journal is such a copy; without
/// it they'd tell the operator to finish the one operation that
/// can't clear the file. One constant, so the pins, the stranger
/// fence and those routes can't drift apart.
pub(super) const CONDITIONAL_RETIREMENT_REMEDY: &str =
    "if it's a superseded switch or replace copy no operation can finish, a Rust revive, \
     restart, or switch rerun of its own lane retires it into `.restarts/custody/retired/` \
     and reports it";

/// Why one record belongs to another route right now.
///
/// Only a pending revive journal pins exact record bytes by
/// digest, so a rewrite there makes completion refuse bytes it can
/// no longer prove. A rename, restart, switch or replace journal
/// carries no such digest, but it reserves the name and still owes
/// its operation — the recorded move, or the target, queue policy,
/// slot plan, departure and tail. A departure marker likewise
/// leaves the record to the stop route that owns it. Tree
/// transactions that sweep a span skip such a lane with a named
/// warning, because the rest of
/// the span can still move safely; a command whose named subject
/// or target is pinned refuses whole instead, since doing only
/// part of what the caller named would read as success.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecordPin {
    Journal,
    Departure,
}

impl RecordPin {
    /// The pin on `name`, when one stands. Callers pass the journal
    /// names and the departing flag from the snapshot they already
    /// judged, so the guard can't disagree with the plan beside it.
    pub(super) fn of(name: &str, departing: bool, journals: &BTreeSet<String>) -> Option<Self> {
        if journals.contains(name) {
            Some(Self::Journal)
        } else if departing {
            Some(Self::Departure)
        } else {
            None
        }
    }

    /// The warning a sweeping rewrite carries for a lane it left
    /// alone, in `plan_rehome`'s shape.
    pub(super) fn skipped_warning(self, name: &str) -> String {
        match self {
            Self::Journal => format!(
                "direct reports: {name:?} carries a pending revive, rename, or restart \
                 journal, so it wasn't rewritten; the journal reserves the name and \
                 still owes its operation, and completion rejudges the carried edge when \
                 it resumes; {CONDITIONAL_RETIREMENT_REMEDY}"
            ),
            Self::Departure => format!(
                "direct reports: {name:?} is departing, so it wasn't rewritten; a stop \
                 route owns its record, and the lane can move once the departure \
                 settles"
            ),
        }
    }

    /// The refusal for a command that named this record itself.
    pub(super) fn refusal(self, what: &str, name: &str) -> AgentError {
        match self {
            Self::Journal => refused(format!(
                "{what} refused: {name:?} carries a pending revive, rename, or restart \
                 journal, which reserves the name and still owes its operation; finish \
                 that journal first; {CONDITIONAL_RETIREMENT_REMEDY}; nothing was changed"
            )),
            Self::Departure => refused(format!(
                "{what} refused: {name:?} is departing, so its record is the one a stop \
                 route pinned; let the departure settle first; nothing was changed"
            )),
        }
    }
}

/// The relay-proof view of one sender record (#2935), name and
/// generation together, so a proof never has to look the name up again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RelaySenderRecord {
    /// The registered name.
    pub name: String,
    /// The record token.
    pub token: String,
    /// The acting identity `(pid, start ticks)`, when pinned.
    pub identity: Option<(u64, u64)>,
    /// The record's slot, when launched in one.
    pub slot: Option<String>,
}

impl RelaySenderRecord {
    fn of(record: &AgentRecord) -> Self {
        Self {
            name: record.name.clone(),
            token: record.token.clone(),
            identity: record
                .acting_process()
                .map(|identity| (identity.pid, identity.starttime_ticks)),
            slot: record.slot.clone(),
        }
    }
}

/// One edge from an agent record to the agent that created or manages it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Edge {
    /// The other agent's name when the edge was written.
    pub(crate) agent: String,
    /// Absolute path of the registry that agent is registered in.
    pub(crate) registry: String,
    /// The other agent's record token when the edge was written.
    pub(crate) token: String,
    /// How the edge was established: [`PROOF_ANCESTRY`] or [`PROOF_ASSIGNED`].
    pub(crate) proof: String,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

/// An explicit start manager and the warning creation produced (#2996).
#[derive(Clone, Debug, Default)]
pub(super) struct StartEdges {
    pub(super) explicit: Option<Edge>,
    pub(super) warning: Option<String>,
    /// Edges prepared once per start, shared by the cap checks and record creation (#3015).
    pub(super) prepared: Option<super::direct_reports::PreparedCreation>,
    /// Direct-report warnings the authoritative cap check produced (#3015).
    pub(super) direct_warnings: Vec<String>,
    /// A `--takes-reports` request set by the CLI for the next start (#3015).
    pub(super) takes: Option<super::direct_reports::TakesRequest>,
    /// What the last `--takes-reports` check settled: source and lane tokens (#3015).
    pub(super) takes_checked: Option<super::direct_reports::TakesChecked>,
    /// The token of the record this start created, set at its creation
    /// seam (#3015): an existing or replaced name never carries it, so
    /// a retained-agent remedy or post-launch delegate can name only
    /// the generation this start made.
    pub(super) created_token: Option<String>,
    pub(super) edges_off: super::coordination::EdgesOff,
}

/// Why a start's management needs saying (#2996): detected ancestry and
/// an explicit `managed_by` disagree, an explicit manager has no
/// ancestry proof behind the start, or no edge could be proved at all.
pub(super) fn start_edge_warning(
    agent: &str,
    ancestry: Option<&Edge>,
    explicit: Option<&Edge>,
) -> Option<String> {
    match (ancestry, explicit) {
        (Some(ancestry), Some(explicit)) if ancestry.token != explicit.token => Some(format!(
            "managed_by records {:?} (--managed-by), but process ancestry proves the caller \
             is {:?}; created_by records {:?}",
            explicit.agent, ancestry.agent, ancestry.agent
        )),
        (None, Some(explicit)) => Some(format!(
            "managed_by records {:?} (--managed-by); process ancestry proves no calling \
             agent, so created_by is unrecorded",
            explicit.agent
        )),
        (None, None) => Some(format!(
            "no managed_by edge could be proved from process ancestry for {agent:?}; it \
             answers to the designated coordinator unless a manager is recorded with \
             --managed-by NAME or `agentctl manage {agent} --by NAME`"
        )),
        _ => None,
    }
}

/// The registry's coordinator designation, `REGISTRY/coordinator.json`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Designation {
    schema: String,
    pub(crate) name: String,
    pub(crate) token: String,
    set_at: f64,
    set_by: Option<Edge>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    pub(crate) unknown: crate::forward_compat::KeptKeys,
}

/// Schema of one per-host coordinator index entry.
const HOST_INDEX_SCHEMA: &str = "agentctl-coordinator-index/v1";
/// Schema of the `coordinator prune-index` report (#724
/// agentctl-test-host-index).
const HOST_INDEX_PRUNE_SCHEMA: &str = "agentctl-coordinator-index-prune/v1";

/// The per-host coordinator index (schema `agentctl-coordinator-index/v1`):
/// directory holding one index file per designated registry, under the
/// host state home (`$XDG_STATE_HOME/agentctl/coordinators`, else
/// `~/.local/state/agentctl/coordinators`; `$AGENTCTL_COORDINATOR_INDEX_DIR`
/// overrides). Per-host state, never under a synced config directory: it
/// lets other tools on this machine (`agent-teams coordinators`) discover
/// who coordinates what, where, without scanning every harness.
pub(crate) fn host_index_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AGENTCTL_COORDINATOR_INDEX_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(state) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(state).join("agentctl/coordinators");
    }
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("~"), PathBuf::from);
    home.join(".local/state/agentctl/coordinators")
}

/// The index file for one registry: the SHA-256 of its absolute path, so
/// two harnesses never collide and no path needs escaping.
pub(crate) fn host_index_path(directory: &Path, registry: &str) -> PathBuf {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(registry.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    directory.join(format!("{hex}.json"))
}

/// One proved host-index entry whose registry no longer exists.
struct HostIndexCandidate {
    path: PathBuf,
    registry: String,
}

/// What one scan of the host index proved, in path order. Scan and removal
/// are separate steps, so removal can re-prove each candidate and a test
/// can change the index between the two.
#[derive(Default)]
struct HostIndexScan {
    candidates: Vec<HostIndexCandidate>,
    kept: Vec<(PathBuf, Value)>,
    ignored: Vec<PathBuf>,
}

/// How one `.json` file in the host index classifies.
enum HostIndexClassification {
    /// A proved entry whose registry is gone, by that registry.
    Gone(String),
    /// Everything else, as its report row.
    Kept(Value),
}

/// A kept row. The registry is named only for a proved entry: an unproved
/// entry's text is untrusted, and no row ever carries an entry's token.
fn host_index_kept(path: &Path, registry: Option<&str>, reason: &str) -> Value {
    let mut row = json!({"path": path.display().to_string(), "reason": reason});
    if let Some(registry) = registry {
        row["registry"] = json!(registry);
    }
    row
}

/// The registry `path` proves, or `None`. Proved means a regular file this
/// user owns, read without following a link, of exactly the v1 index
/// schema, naming a nonempty absolute registry, under the file name that
/// registry hashes to. Other fields are ignored, so a v1 field addition
/// never strands an entry, and a future schema is kept, never deleted.
fn proved_host_index_registry(directory: &Path, path: &Path) -> Option<String> {
    let entry = agent_queue::fsio::read_json(path).ok()?;
    if entry.get("schema")?.as_str()? != HOST_INDEX_SCHEMA {
        return None;
    }
    let registry = entry.get("registry")?.as_str()?;
    if registry.is_empty() || !Path::new(registry).is_absolute() {
        return None;
    }
    if path.file_name() != host_index_path(directory, registry).file_name() {
        return None;
    }
    Some(registry.to_owned())
}

/// Classify one index entry. A registry is gone only when looking at the
/// path itself reports it not found: a directory there (a link to one
/// counts) exists, and a file, a broken link, a path under a file, or a
/// permission error proves neither, so the entry is kept. A registry
/// directory whose designation is gone exists too; readers already hide
/// it, and this cleanup deletes only entries whose registry is gone.
fn classify_host_index_entry(directory: &Path, path: &Path) -> HostIndexClassification {
    let Some(registry) = proved_host_index_registry(directory, path) else {
        return HostIndexClassification::Kept(host_index_kept(path, None, "unproved-entry"));
    };
    match fs::symlink_metadata(&registry) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            HostIndexClassification::Gone(registry)
        }
        Ok(_) if fs::metadata(&registry).is_ok_and(|metadata| metadata.is_dir()) => {
            HostIndexClassification::Kept(host_index_kept(path, Some(&registry), "registry-exists"))
        }
        _ => HostIndexClassification::Kept(host_index_kept(
            path,
            Some(&registry),
            "unproved-registry",
        )),
    }
}

/// Scan `directory` in path order. An absent index is an empty scan and is
/// never created; any other listing error fails the whole run before any
/// deletion, so a partial scan never reports a complete cleanup. Only a
/// name ending in exactly `.json` is an entry candidate; everything else,
/// atomic-write temporaries included, is ignored and untouched.
fn scan_host_index(directory: &Path) -> Result<HostIndexScan> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(HostIndexScan::default());
        }
        Err(error) => {
            return Err(fail(format!(
                "cannot read coordinator index {}: {error}",
                directory.display()
            )));
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            fail(format!(
                "cannot read coordinator index {}: {error}",
                directory.display()
            ))
        })?;
        paths.push(entry.path());
    }
    paths.sort();
    let mut scan = HostIndexScan::default();
    for path in paths {
        if !path
            .file_name()
            .is_some_and(|name| name.as_bytes().ends_with(b".json"))
        {
            scan.ignored.push(path);
            continue;
        }
        match classify_host_index_entry(directory, &path) {
            HostIndexClassification::Gone(registry) => {
                scan.candidates.push(HostIndexCandidate { path, registry });
            }
            HostIndexClassification::Kept(row) => scan.kept.push((path, row)),
        }
    }
    Ok(scan)
}

/// The report row of one candidate, removed or to be removed.
fn host_index_candidate_row(candidate: &HostIndexCandidate) -> Value {
    json!({
        "path": candidate.path.display().to_string(),
        "registry": candidate.registry,
    })
}

/// The one JSON document a prune prints: `would_remove` for a preview,
/// `removed` for an apply, and every kept, failed, and ignored path.
fn host_index_prune_report(
    directory: &Path,
    apply: bool,
    changed: Vec<Value>,
    mut kept: Vec<(PathBuf, Value)>,
    failed: Vec<Value>,
    ignored: Vec<PathBuf>,
) -> Value {
    kept.sort_by(|left, right| left.0.cmp(&right.0));
    let mut report = json!({
        "schema": HOST_INDEX_PRUNE_SCHEMA,
        "index": directory.display().to_string(),
        "apply": apply,
        "kept": kept.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
        "failed": failed,
        "ignored": ignored
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>(),
    });
    report[if apply { "removed" } else { "would_remove" }] = json!(changed);
    report
}

/// Delete the candidates `scan` proved, re-proving each one immediately
/// before its unlink: only the same proved registry, still gone, is
/// deleted. A registry recreated, an entry rewritten, or a now-unproved
/// entry is kept with its new reason, and an entry already vanished counts
/// removed. A failed unlink is recorded and the rest still run; the index
/// directory is synced once when anything was unlinked, and a sync error
/// is a failed row naming the index, never a lost report.
///
/// No index lock exists and older writers would not take a new one, so one
/// race remains: a registry recreated and designated between the recheck
/// and the unlink can lose its entry until the next `coordinator set`. The
/// designation file stays the authority and no registry state is touched.
fn apply_host_index_prune(directory: &Path, scan: HostIndexScan) -> Value {
    let HostIndexScan {
        candidates,
        mut kept,
        ignored,
    } = scan;
    let mut removed = Vec::new();
    let mut failed = Vec::new();
    let mut unlinked = false;
    for candidate in candidates {
        if matches!(
            fs::symlink_metadata(&candidate.path),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ) {
            removed.push(host_index_candidate_row(&candidate));
            continue;
        }
        match classify_host_index_entry(directory, &candidate.path) {
            HostIndexClassification::Gone(registry) if registry == candidate.registry => {
                match fs::remove_file(&candidate.path) {
                    Ok(()) => {
                        unlinked = true;
                        removed.push(host_index_candidate_row(&candidate));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        removed.push(host_index_candidate_row(&candidate));
                    }
                    Err(error) => failed.push(json!({
                        "path": candidate.path.display().to_string(),
                        "error": error.to_string(),
                    })),
                }
            }
            HostIndexClassification::Gone(registry) => kept.push((
                candidate.path.clone(),
                host_index_kept(&candidate.path, Some(&registry), "entry-changed"),
            )),
            HostIndexClassification::Kept(row) => kept.push((candidate.path, row)),
        }
    }
    if unlinked {
        if let Err(error) = agent::sync_directory(directory) {
            failed.push(json!({
                "path": directory.display().to_string(),
                "error": error.to_string(),
            }));
        }
    }
    host_index_prune_report(directory, true, removed, kept, failed, ignored)
}

/// Preview or carry out a prune of the index at `directory`.
fn prune_host_index_in(directory: &Path, apply: bool) -> Result<Value> {
    let scan = scan_host_index(directory)?;
    if apply {
        return Ok(apply_host_index_prune(directory, scan));
    }
    let would_remove = scan
        .candidates
        .iter()
        .map(host_index_candidate_row)
        .collect();
    Ok(host_index_prune_report(
        directory,
        false,
        would_remove,
        scan.kept,
        Vec::new(),
        scan.ignored,
    ))
}

/// `coordinator prune-index` (#724 agentctl-test-host-index): preview,
/// or with `apply` delete, the proved entries of this host's coordinator
/// index whose registry no longer exists. Host-wide and registry-free: it
/// reads no registry and needs no Herdr, because the registries in
/// question are gone.
///
/// # Errors
///
/// The index directory exists but cannot be listed, so no complete scan
/// can be reported and nothing is deleted.
pub(crate) fn prune_host_index(apply: bool) -> Result<Value> {
    prune_host_index_in(&host_index_dir(), apply)
}

/// The `origin` URL from a git config file's first `[remote "origin"]`
/// section, or `None`. A plain text read: no git subprocess, no network.
fn git_origin_url(config: &Path) -> Option<String> {
    let text = fs::read_to_string(config).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_origin = trimmed == "[remote \"origin\"]";
            continue;
        }
        if in_origin {
            if let Some(url) = trimmed.strip_prefix("url =") {
                return Some(url.trim().to_owned());
            }
        }
    }
    None
}

/// Origin URLs of the git checkouts at `harness_cwd` itself and its
/// immediate children (sorted, at most eight): where the harness's
/// primary checkout lives is a layout fact this cheap scan covers.
pub(crate) fn harness_repo_origins(harness_cwd: &Path) -> Vec<String> {
    let mut candidates = vec![harness_cwd.to_path_buf()];
    if let Ok(entries) = fs::read_dir(harness_cwd) {
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        children.sort();
        candidates.extend(children);
    }
    let mut origins = Vec::new();
    for candidate in candidates.into_iter().take(9) {
        let dotgit = candidate.join(".git");
        let config = if dotgit.is_dir() {
            dotgit.join("config")
        } else if let Ok(pointer) = fs::read_to_string(&dotgit) {
            // A worktree's `.git` file points at its gitdir; its config is
            // the gitdir's own or the shared one its commondir names.
            let Some(gitdir) = pointer.trim().strip_prefix("gitdir:") else {
                continue;
            };
            let gitdir = PathBuf::from(gitdir.trim());
            if gitdir.join("config").exists() {
                gitdir.join("config")
            } else if let Ok(common) = fs::read_to_string(gitdir.join("commondir")) {
                let common = common.trim();
                let base = if Path::new(common).is_absolute() {
                    PathBuf::from(common)
                } else {
                    gitdir.join(common)
                };
                base.join("config")
            } else {
                continue;
            }
        } else {
            continue;
        };
        if let Some(url) = git_origin_url(&config) {
            if !origins.contains(&url) {
                origins.push(url);
            }
        }
    }
    origins
}

/// The agent-teams state directory declarations live under
/// (`$AGENT_TEAMS_STATE_DIR`, `$XDG_STATE_HOME/agent-teams`, or
/// `~/.local/state/agent-teams`).
pub(crate) fn agent_teams_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AGENT_TEAMS_STATE_DIR") {
        PathBuf::from(dir)
    } else if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        PathBuf::from(xdg).join("agent-teams")
    } else {
        let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("~"), PathBuf::from);
        home.join(".local/state/agent-teams")
    }
}

/// Whether a declaration's `deliverer.registry` text names `registry`: `~/` expanded, then both
/// sides canonicalized (symlinks, `..`, a trailing `/`), so a differently spelled path to the
/// same registry still matches. When either side does not resolve, the spelled paths are
/// compared component by component.
fn names_registry(declared: &str, registry: &Path) -> bool {
    if declared.is_empty() {
        return false;
    }
    let expanded = match (declared.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(declared),
    };
    match (fs::canonicalize(&expanded), fs::canonicalize(registry)) {
        (Ok(left), Ok(right)) => left == right,
        _ => expanded.as_path() == registry,
    }
}

/// Every agent-teams declaration under `teams_state` (`teams.d/<team>/declaration.json`), as
/// `(declaration path, document)` sorted by path. Best-effort: an unreadable declaration is
/// skipped.
fn declarations_all(teams_state: &Path) -> Vec<(PathBuf, Value)> {
    let Ok(entries) = fs::read_dir(teams_state.join("teams.d")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path().join("declaration.json"))
        .filter(|path| path.exists())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let document: Value = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
            Some((path, document))
        })
        .collect()
}

/// Whether a declaration's deliverer names `registry`.
fn declaration_names_registry(document: &Value, registry: &Path) -> bool {
    document
        .get("deliverer")
        .and_then(|deliverer| deliverer.get("registry"))
        .and_then(Value::as_str)
        .is_some_and(|declared| names_registry(declared, registry))
}

/// Every agent-teams declaration under `teams_state` whose deliverer names `registry`, as
/// `(declaration path, document)` sorted by path.
fn declarations_naming(teams_state: &Path, registry: &Path) -> Vec<(PathBuf, Value)> {
    declarations_all(teams_state)
        .into_iter()
        .filter(|(_, document)| declaration_names_registry(document, registry))
        .collect()
}

/// The team whose `agent-teams` declaration names `registry` as its
/// queue deliverer, if any. Reads the agent-teams state layout
/// (`teams.d/<team>/declaration.json` under [`agent_teams_state_dir`])
/// best-effort: a discovery hint, never an authority.
pub(crate) fn declared_team_for_registry(registry: &str) -> Option<String> {
    declarations_naming(&agent_teams_state_dir(), Path::new(registry))
        .into_iter()
        .find_map(|(_, document)| {
            document
                .get("team")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
}

/// A declaration's pinned coordinator process (`coordinator.designation: "pinned"`), when it
/// pins one: `Some(None)` for a pin whose identity does not parse.
fn pinned_designation(document: &Value) -> Option<Option<CustomProcessIdentity>> {
    let coordinator = document.get("coordinator")?;
    if coordinator.get("designation").and_then(Value::as_str) != Some("pinned") {
        return None;
    }
    Some(
        coordinator
            .get("harness_identity")
            .cloned()
            .and_then(|identity| serde_json::from_value(identity).ok()),
    )
}

/// The designation a handover writes into a declaration in place of a pinned process.
fn registry_designation() -> Value {
    json!({"designation": "registry", "comment": "the registry's own coordinator designation; agentctl keeps it current"})
}

/// Red flags for every agent-teams declaration naming `registry`, in the
/// same vocabulary as `agent-teams check` (#721): the delivery target a
/// declaration resolves to (its pinned agent, else the designated
/// coordinator) against this registry's records and control tree, and a
/// pinned coordinator process. Each flag names its fix and a `severity`:
/// `error` when messages to or from the team fail today, `warning` for a
/// standing risk. `watch-agents` surfaces these each pass, reading
/// declarations from `teams_state`.
pub(crate) fn team_declaration_flags(registry: &Path, teams_state: &Path) -> Vec<Value> {
    let registry_text = registry.display().to_string();
    let designated = fs::read_to_string(registry.join(DESIGNATION_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("name").and_then(Value::as_str).map(str::to_owned));
    // Every listed agent directory (a queue made ahead of registration counts), and for those
    // with a readable record: name -> (lifecycle, managed_by agent).
    let listed = agent_queue::registry::names(registry).map_err(|error| error.to_string());
    let mut records: std::collections::BTreeMap<String, (String, Option<String>)> =
        std::collections::BTreeMap::new();
    for name in listed.as_deref().unwrap_or_default() {
        let Ok(directory) = agent_queue::registry::directory(registry, name) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(directory.join("agent.json")) else {
            continue;
        };
        let Ok(document) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        records.insert(
            name.clone(),
            (
                document
                    .get("lifecycle")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                document
                    .get(MANAGED_BY)
                    .and_then(|edge| edge.get("agent"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
        );
    }
    let root_of = |agent: &str| {
        // A seen set ends this walk, not a depth bound. A nominal
        // chain has no reason to stop at an arbitrary length, while
        // a cycle mustn't send the walk round for ever; it yields
        // the last distinct name before the repeat, so the flag
        // still names a deterministic lane.
        let mut current = agent.to_owned();
        let mut seen = BTreeSet::from([current.clone()]);
        loop {
            match records.get(&current).and_then(|(_, parent)| parent.clone()) {
                Some(parent) if seen.insert(parent.clone()) => current = parent,
                _ => break,
            }
        }
        current
    };
    let mut flags = Vec::new();
    let mut teams = BTreeSet::new();
    for (_, document) in declarations_naming(teams_state, registry) {
        let team = document
            .get("team")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_owned();
        teams.insert(team.clone());
        let mut push = |kind: &str, detail: String, fix: String| {
            let severity = match kind {
                "target-missing"
                | "target-archived"
                | "target-not-live"
                | "designation-not-live" => "error",
                _ => "warning",
            };
            flags.push(json!({"team": team, "kind": kind, "severity": severity, "detail": detail, "fix": fix}));
        };
        // A pinned coordinator process decides who may send for the team, whatever the
        // deliverer; after a handover it names the old harness.
        if let Some(identity) = pinned_designation(&document) {
            // As `agent-teams check` judges it: a pin it cannot show alive refuses every send.
            let live = identity.is_some_and(|identity| {
                agent_queue::identity::liveness(&identity) == ProcessLiveness::Alive
            });
            if !live {
                push(
                    "designation-not-live",
                    format!("team {team}: declaration pins a coordinator harness process that is not live; every send for the team is refused as sender-not-coordinator"),
                    format!("run `agentctl coordinator set NEW` (it rewrites the pin), or re-run `agent-teams init {team} --registry {registry_text}`"),
                );
            } else {
                push(
                    "pinned-designation",
                    format!("team {team}: declaration pins the coordinator's harness process; when that session is retired its successor cannot send for the team"),
                    format!("re-run `agent-teams init {team} --registry {registry_text}` so sender standing follows the designated coordinator"),
                );
            }
        }
        if document
            .get("deliverer")
            .and_then(|deliverer| deliverer.get("kind"))
            .and_then(Value::as_str)
            != Some("agentctl-queue")
        {
            continue;
        }
        let pinned = document
            .get("deliverer")
            .and_then(|deliverer| deliverer.get("agent"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(agent) = &pinned {
            push(
                "pinned-agent",
                format!("team {team}: declaration pins deliverer agent {agent:?}; a pinned name goes stale when that agent is retired"),
                format!("re-run `agent-teams init {team} --registry {registry_text}` so delivery resolves the designated coordinator at send time"),
            );
        }
        let target = pinned.clone().or_else(|| designated.clone());
        let Some(target) = target else {
            push(
                "target-missing",
                format!("team {team}: registry has no designated coordinator to deliver to"),
                "run `agentctl coordinator set NEW`, then `agent-teams check`".to_owned(),
            );
            continue;
        };
        if let (Some(agent), Some(root)) = (&pinned, &designated) {
            if agent != root {
                push(
                    "target-not-designated",
                    format!("team {team}: declaration delivers to {agent:?} but the designated coordinator is {root:?}"),
                    format!("re-run `agent-teams init {team} --registry {registry_text}` to drop the pin, or `agentctl coordinator set {agent}`"),
                );
            }
        }
        // A record wins over any archived generation of the same name; the archive is matched by
        // recorded name, never a file-name prefix, and decides for a directory without a record
        // (a queue recreated after the stop); a registry that cannot be read proves nothing.
        let listed_target = match &listed {
            Ok(names) => Ok(names.contains(&target)),
            Err(error) => Err(error.clone()),
        };
        let recorded = listed_target.as_ref().is_ok_and(|listed| {
            *listed
                && agent_queue::registry::record_directories(registry, &target)
                    .is_ok_and(|found| !found.is_empty())
        });
        match listed_target {
            Err(error) => push(
                "target-unknown",
                format!("team {team}: could not list this registry to find delivery target {target:?} ({error})"),
                "make the registry readable to this user, then `agent-teams check`".to_owned(),
            ),
            Ok(_) if recorded => match records.get(&target) {
                Some((lifecycle, _)) if !matches!(lifecycle.as_str(), "running" | "starting") => {
                    push(
                        "target-not-live",
                        format!("team {team}: delivery target {target:?} is not live (lifecycle {lifecycle})"),
                        format!("revive it (`agentctl revive {target}`) or designate its successor: `agentctl coordinator set NEW`"),
                    );
                }
                _ => {}
            },
            Ok(listed) => match agent_queue::registry::archived(registry, &target) {
                Ok(true) => push(
                    "target-archived",
                    format!("team {team}: delivery target {target:?} is archived in this registry"),
                    "run `agentctl coordinator set NEW` to designate a live coordinator".to_owned(),
                ),
                // A queue made ahead of registration.
                Ok(false) if listed => {}
                Ok(false) => push(
                    "target-missing",
                    format!("team {team}: delivery target {target:?} has no agent record in this registry"),
                    "run `agentctl coordinator set NEW` to designate a live coordinator, then `agent-teams check`".to_owned(),
                ),
                Err(error) => push(
                    "target-unknown",
                    format!("team {team}: could not read this registry's archive for delivery target {target:?} ({error})"),
                    "make the registry readable to this user, then `agent-teams check`".to_owned(),
                ),
            },
        }
        if let Some(parent) = records.get(&target).and_then(|(_, parent)| parent.clone()) {
            push(
                "target-is-child",
                format!("team {team}: delivery target {target:?} is managed by {parent:?}; it is a child tab, not the root coordinator"),
                format!("designate the root instead: `agentctl coordinator set {}`", root_of(&target)),
            );
        }
        let root = root_of(&target);
        if designated.as_deref() != Some(root.as_str()) && records.contains_key(&root) {
            push(
                "tree-root-mismatch",
                format!("team {team}: the root of {target:?}'s managed-by tree is {root:?}, not the designated coordinator"),
                format!("run `agentctl coordinator set {root}` if that root should coordinate"),
            );
        }
        if let Some(root) = &designated {
            if let Some(parent) = records.get(root).and_then(|(_, parent)| parent.clone()) {
                push(
                    "designated-not-root",
                    format!("team {team}: designated coordinator {root:?} is managed by {parent:?}; a coordinator must be the root of its control tree"),
                    format!("run `agentctl manage {root} --clear`, or designate its root: `agentctl coordinator set {parent}`"),
                );
            }
        }
    }
    flags.extend(machine_link_flags(
        &teams,
        teams_state,
        crate::agent::now_millis(),
    ));
    flags
}

/// How long the link to a machine may be gone before it is a red flag.
const LINK_DOWN_MILLIS: u64 = 300_000;

/// A red flag for each machine of `teams` (`agent-teams machine add`) whose
/// link has not worked for five minutes: a dead machine cannot say so itself.
/// Its words stay the same while it is down, so it is told once.
fn machine_link_flags(teams: &BTreeSet<String>, teams_state: &Path, now: u64) -> Vec<Value> {
    let read = |path: &Path| {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or_default()
    };
    let mut records: Vec<PathBuf> = fs::read_dir(teams_state.join("machines"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
        .collect();
    records.sort();
    let mut flags = Vec::new();
    for path in records {
        let record = read(&path);
        let (Some(name), Some(team)) = (record["name"].as_str(), record["team"].as_str()) else {
            continue;
        };
        if !teams.contains(team) {
            continue;
        }
        let link = read(&teams_state.join(format!("links/machine-{name}.json")));
        // Closed on purpose with `agent-teams link down`.
        if link["manual"] == true && link["state"] == "down" {
            continue;
        }
        // A link that never worked counts from the setup.
        let last = link["last_ok"]
            .as_str()
            .and_then(crate::chat_runtime::parse_rfc3339_millis)
            .or_else(|| {
                let set_up = fs::metadata(&path)
                    .and_then(|found| found.modified())
                    .ok()?;
                let age = set_up.duration_since(std::time::UNIX_EPOCH).ok()?;
                u64::try_from(age.as_millis()).ok()
            })
            .unwrap_or(0);
        if now.saturating_sub(last) < LINK_DOWN_MILLIS {
            continue;
        }
        let since = link["last_ok"]
            .as_str()
            .map_or_else(|| "it was set up".to_owned(), str::to_owned);
        flags.push(json!({"team": team, "kind": "link-down", "severity": "error",
            "detail": format!("machine {name}: no contact since {since}; its agents may still run, and messages wait on both sides"),
            "fix": format!("run `agent-teams machine check {name}`")}));
    }
    flags
}

/// The receiving-host notices agent-teams leaves when it refuses a message as undeliverable
/// (`teams.d/<team>/notices/<id>.json`), for every team whose declaration names `registry`,
/// as `(notice path, notice)` sorted by path. A notice for a message already told about (one
/// in `notices-told/`) carries `"repeat": true`.
pub(crate) fn team_undeliverable_notices(
    registry: &Path,
    teams_state: &Path,
) -> Vec<(PathBuf, Value)> {
    let mut found = Vec::new();
    for (path, _) in declarations_naming(teams_state, registry) {
        let Some(team_dir) = path.parent() else {
            continue;
        };
        let Ok(entries) = fs::read_dir(team_dir.join("notices")) else {
            continue;
        };
        for entry in entries.flatten() {
            let notice_path = entry.path();
            if notice_path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(mut notice) = fs::read_to_string(&notice_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            else {
                continue;
            };
            // A sender's retry refused again rewrites the same notice; the coordinator has been
            // told about that message once already.
            if let Some(file_name) = notice_path.file_name() {
                if team_dir.join("notices-told").join(file_name).exists() {
                    notice["repeat"] = json!(true);
                }
            }
            found.push((notice_path, notice));
        }
    }
    found.sort_by(|left, right| left.0.cmp(&right.0));
    found
}

/// Move a notice the coordinator has been told about out of `notices/` into its sibling
/// `notices-told/`, so it is told once and the record stays for a person to read.
pub(crate) fn acknowledge_team_notice(path: &Path) -> std::io::Result<()> {
    let (Some(notices), Some(file_name)) = (path.parent(), path.file_name()) else {
        return Ok(());
    };
    let Some(team_dir) = notices.parent() else {
        return Ok(());
    };
    let told = team_dir.join("notices-told");
    fs::create_dir_all(&told)?;
    fs::rename(path, told.join(file_name))
}

/// How `agentctl manage` changes an agent's controller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManageAction {
    /// Make the calling agent, proved by its process ancestry, the controller.
    Caller,
    /// Make this registered agent the controller.
    By(String),
    /// Remove the controller; the agent then answers to the designated coordinator.
    Clear,
    /// Record the agent as pinned, a persistent lane (#917 chat-bang-commands).
    Pin,
    /// Remove the explicit pinned flag; the derived classification applies again.
    Unpin,
}

/// Whether `record` counts as pinned for `!who` and `tree` (#917): the explicit flag wins;
/// otherwise the designated coordinator, an agent in `restore.json` `agents[]`, or an agent
/// that manages another agent counts as pinned. Returns the value and its source.
pub(crate) fn pinned_classification(
    record: &AgentRecord,
    designated: Option<&str>,
    restore_agents: &BTreeSet<String>,
    has_children: bool,
) -> (bool, &'static str) {
    if let Some(value) = record.pinned_explicit() {
        return (value, "explicit");
    }
    if Some(record.name.as_str()) == designated {
        return (true, "coordinator");
    }
    if restore_agents.contains(&record.name) {
        return (true, "restore");
    }
    if has_children {
        return (true, "manager");
    }
    (false, "none")
}

/// The agent names `restore.json` lists as desired state, refusing
/// a configuration this run couldn't judge (#3437 review). An
/// absent file, or one without an `agents` list, names nobody; a
/// pipe, a dangling link or invalid JSON refuses by name, because
/// an effectful caller such as the gentle shutdown mustn't exit
/// nobody and call that a shutdown.
pub(crate) fn restore_agent_names_checked(registry: &Path) -> Result<BTreeSet<String>> {
    let path = registry.join(crate::restore::CONFIG_FILE);
    let Some(text) = crate::restore::read_config_text(&path)? else {
        return Ok(BTreeSet::new());
    };
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
    Ok(document
        .get("agents")
        .and_then(Value::as_array)
        .map(|agents| {
            agents
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}

/// The best-effort reading for classification — the tree's pinned
/// source, `!who`, and the watch pass's re-pin list. Those passes
/// shouldn't fail over a hint, so damage names nobody here; it
/// just can't hang them any more (#3437 review).
pub(crate) fn restore_agent_names(registry: &Path) -> BTreeSet<String> {
    restore_agent_names_checked(registry).unwrap_or_default()
}

impl AgentRecord {
    /// The raw value stored under `key`, from the flat record or a
    /// nested row's extensions: the one flat-or-nested read the
    /// additive record fields below share.
    pub(super) fn field(&self, key: &str) -> Option<&Value> {
        match &self.nested {
            Some(nested) => nested.extensions().get(key),
            None => self.extra.get(key),
        }
    }

    /// Store `value` under `key` where [`Self::field`] reads it, or
    /// remove the key when `value` is `None`, so a record without
    /// the field carries no key at all.
    pub(super) fn set_field(&mut self, key: &str, value: Option<Value>) {
        match (&mut self.nested, value) {
            (Some(nested), Some(value)) => {
                nested.extensions_mut().insert(key.to_owned(), value);
            }
            (Some(nested), None) => {
                nested.extensions_mut().remove(key);
            }
            (None, Some(value)) => {
                self.extra.insert(key.to_owned(), value);
            }
            (None, None) => {
                self.extra.remove(key);
            }
        }
    }

    /// The edge stored under `key`, from the flat record or a nested row's extensions. A value
    /// that is not a well-formed edge reads as absent.
    pub(super) fn edge(&self, key: &str) -> Option<Edge> {
        let value = self.edge_value(key)?;
        serde_json::from_value::<Edge>(value.clone())
            .ok()
            .filter(|edge| name(&edge.agent).is_ok() && !edge.token.is_empty())
    }

    /// The raw value stored under `key`, before edge validation.
    fn edge_value(&self, key: &str) -> Option<&Value> {
        match &self.nested {
            Some(nested) => nested.extensions().get(key),
            None => self.extra.get(key),
        }
    }

    /// Whether `key` records something that is not a well-formed
    /// edge, a proof-less edge included (#3127). Such a value orders
    /// and manages nobody, exactly as an absent edge does, but a
    /// detail view can say a recorded edge did not count instead of
    /// claiming none was recorded.
    pub(super) fn edge_malformed(&self, key: &str) -> bool {
        self.edge_value(key).is_some() && self.edge(key).is_none()
    }

    /// Store `edge` under `key`, or remove it.
    pub(super) fn set_edge(&mut self, key: &str, edge: Option<&Edge>) {
        let map = match &mut self.nested {
            Some(nested) => nested.extensions_mut(),
            None => {
                match edge {
                    Some(edge) => {
                        self.extra
                            .insert(key.to_owned(), serde_json::to_value(edge).expect("edge"));
                    }
                    None => {
                        self.extra.remove(key);
                    }
                }
                return;
            }
        };
        match edge {
            Some(edge) => {
                map.insert(key.to_owned(), serde_json::to_value(edge).expect("edge"));
            }
            None => {
                map.remove(key);
            }
        }
    }

    /// The record's `role` field, when it carries one: the flat record's
    /// or a nested row's extensions. Only a `liaison` role ranks (a lead
    /// seat, #2950); coordinator role marks no longer rank an agent.
    pub(super) fn record_role(&self) -> Option<String> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get("role"),
            None => self.extra.get("role"),
        }?;
        value.as_str().map(str::to_owned)
    }

    /// The explicit pinned flag (#917 chat-bang-commands): `Some` when the record carries a
    /// `pinned` key, from the flat record or a nested row's extensions.
    pub(super) fn pinned_explicit(&self) -> Option<bool> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(PINNED),
            None => self.extra.get(PINNED),
        }?;
        value.as_bool()
    }

    /// Store or clear the explicit pinned flag.
    pub(super) fn set_pinned(&mut self, pinned: Option<bool>) {
        match &mut self.nested {
            Some(nested) => {
                let map = nested.extensions_mut();
                match pinned {
                    Some(value) => {
                        map.insert(PINNED.to_owned(), json!(value));
                    }
                    None => {
                        map.remove(PINNED);
                    }
                }
            }
            None => match pinned {
                Some(value) => {
                    self.extra.insert(PINNED.to_owned(), json!(value));
                }
                None => {
                    self.extra.remove(PINNED);
                }
            },
        }
    }

    /// Whether this agent is standing ([`STANDING`]).
    pub(super) fn standing(&self) -> bool {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(STANDING),
            None => self.extra.get(STANDING),
        };
        value == Some(&Value::Bool(true))
    }

    /// The Herdr tab viewing this agent ([`VIEWER_TAB`]), when one is named.
    pub(super) fn viewer_tab(&self) -> Option<String> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(VIEWER_TAB),
            None => self.extra.get(VIEWER_TAB),
        }?;
        value.as_str().map(str::to_owned)
    }

    /// Name the Herdr tab viewing this agent, or clear it; a record with no
    /// viewer carries no field.
    pub(super) fn set_viewer_tab(&mut self, tab: Option<&str>) {
        if tab.is_none() {
            self.set_viewer_kind(None);
            self.set_viewer_created_at(None);
        }
        match &mut self.nested {
            Some(nested) => {
                let map = nested.extensions_mut();
                match tab {
                    Some(tab) => {
                        map.insert(VIEWER_TAB.to_owned(), json!(tab));
                    }
                    None => {
                        map.remove(VIEWER_TAB);
                    }
                }
            }
            None => match tab {
                Some(tab) => {
                    self.extra.insert(VIEWER_TAB.to_owned(), json!(tab));
                }
                None => {
                    self.extra.remove(VIEWER_TAB);
                }
            },
        }
    }

    /// What the viewer tab runs (`console` or `tail`), when recorded (#1879).
    pub(super) fn viewer_kind(&self) -> Option<String> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(VIEWER_KIND),
            None => self.extra.get(VIEWER_KIND),
        }?;
        value.as_str().map(str::to_owned)
    }

    /// When the recorded viewer tab was created (unix seconds, #1973).
    pub(super) fn viewer_created_at(&self) -> Option<f64> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(VIEWER_CREATED),
            None => self.extra.get(VIEWER_CREATED),
        }?;
        value.as_f64()
    }

    /// Record when the viewer tab was created, or clear it with the tab.
    pub(super) fn set_viewer_created_at(&mut self, at: Option<f64>) {
        match &mut self.nested {
            Some(nested) => {
                let map = nested.extensions_mut();
                match at {
                    Some(at) => {
                        map.insert(VIEWER_CREATED.to_owned(), json!(at));
                    }
                    None => {
                        map.remove(VIEWER_CREATED);
                    }
                }
            }
            None => match at {
                Some(at) => {
                    self.extra.insert(VIEWER_CREATED.to_owned(), json!(at));
                }
                None => {
                    self.extra.remove(VIEWER_CREATED);
                }
            },
        }
    }

    /// Record what the viewer tab runs, or clear it with the tab.
    pub(super) fn set_viewer_kind(&mut self, kind: Option<&str>) {
        match &mut self.nested {
            Some(nested) => {
                let map = nested.extensions_mut();
                match kind {
                    Some(kind) => {
                        map.insert(VIEWER_KIND.to_owned(), json!(kind));
                    }
                    None => {
                        map.remove(VIEWER_KIND);
                    }
                }
            }
            None => match kind {
                Some(kind) => {
                    self.extra.insert(VIEWER_KIND.to_owned(), json!(kind));
                }
                None => {
                    self.extra.remove(VIEWER_KIND);
                }
            },
        }
    }

    /// What this agent is for ([`PURPOSE`]), when a purpose is recorded.
    pub(super) fn purpose(&self) -> Option<String> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(PURPOSE),
            None => self.extra.get(PURPOSE),
        }?;
        value.as_str().map(str::to_owned)
    }

    /// Record what this agent is for, or clear it; a record with no purpose
    /// carries no field. Display-only: nothing here prompts the agent.
    pub(super) fn set_purpose(&mut self, purpose: Option<&str>) {
        match &mut self.nested {
            Some(nested) => {
                let map = nested.extensions_mut();
                match purpose {
                    Some(purpose) => {
                        map.insert(PURPOSE.to_owned(), json!(purpose));
                    }
                    None => {
                        map.remove(PURPOSE);
                    }
                }
            }
            None => match purpose {
                Some(purpose) => {
                    self.extra.insert(PURPOSE.to_owned(), json!(purpose));
                }
                None => {
                    self.extra.remove(PURPOSE);
                }
            },
        }
    }

    /// Mark this agent standing, or not; a record that is not standing carries no field.
    pub(super) fn set_standing(&mut self, standing: bool) {
        match (&mut self.nested, standing) {
            (Some(nested), true) => {
                nested
                    .extensions_mut()
                    .insert(STANDING.to_owned(), Value::Bool(true));
            }
            (Some(nested), false) => {
                nested.extensions_mut().remove(STANDING);
            }
            (None, true) => {
                self.extra.insert(STANDING.to_owned(), Value::Bool(true));
            }
            (None, false) => {
                self.extra.remove(STANDING);
            }
        }
    }

    /// The pinned process ID to report as this agent's, only when it belongs to the current
    /// boot: after a restart the recorded PID may be an unrelated process.
    fn current_harness_pid(&self, boot_id: Option<&str>) -> Option<u64> {
        self.acting_process()
            .filter(|identity| Some(identity.boot_id.as_str()) == boot_id)
            .map(|identity| identity.pid)
    }

    /// Tokens of this agent's earlier generations, newest last: the
    /// flat record's `former_tokens`, or a nested row's extensions
    /// entry, as [`Self::edge`] reads its field — the field source
    /// is the record kind's, so a nested parent's earlier token
    /// resolves a child's edge.
    pub(super) fn former_tokens(&self) -> Vec<String> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(FORMER_TOKENS),
            None => self.extra.get(FORMER_TOKENS),
        };
        value
            .and_then(Value::as_array)
            .map(|tokens| {
                tokens
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// [`Self::former_tokens`] only when the stored shape is the
    /// one writers produce: absent, or an array of strings. A
    /// reader claiming an agent missing (#3056) must not turn
    /// unreadable identity evidence into no former tokens.
    fn former_tokens_checked(&self) -> Option<Vec<String>> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(FORMER_TOKENS),
            None => self.extra.get(FORMER_TOKENS),
        };
        match value {
            None => Some(Vec::new()),
            Some(Value::Array(tokens)) => tokens
                .iter()
                .map(|token| token.as_str().map(str::to_owned))
                .collect(),
            Some(_) => None,
        }
    }

    /// Record that this generation replaces one whose token was `previous`, when `referenced`
    /// says an edge or the designation names that token (or earlier ones were already kept), and
    /// carry the edges a nested row kept in its extensions into the flat record a revive writes.
    /// A registry that uses no edges and no designation gets no new field.
    pub(super) fn succeed(&mut self, previous: &AgentRecord, referenced: bool) {
        let mut tokens = previous.former_tokens();
        if referenced || !tokens.is_empty() {
            tokens.push(previous.token.clone());
            let skip = tokens.len().saturating_sub(FORMER_TOKENS_MAX);
            let tokens: Vec<String> = tokens.into_iter().skip(skip).collect();
            self.extra.insert(FORMER_TOKENS.to_owned(), json!(tokens));
        }
        if self.nested.is_none() {
            for key in [CREATED_BY, MANAGED_BY] {
                if let Some(edge) = previous.edge(key) {
                    self.extra
                        .insert(key.to_owned(), serde_json::to_value(edge).expect("edge"));
                }
            }
        }
        if previous.standing() {
            self.set_standing(true);
        }
        // A team-speaker grant is the agent's, not the generation's
        // (#3135): a revive keeps it beside the edges. The raw field
        // is carried, not the decoded grant, so a value a newer
        // agentctl wrote survives a revive by this one.
        if let Some(grant) = previous.field(super::org::TEAM_SPEAKER) {
            let grant = grant.clone();
            self.set_field(super::org::TEAM_SPEAKER, Some(grant));
        }
        // The role, park, and unowned marker are the agent's too,
        // carried raw so a value a newer build wrote survives this
        // one's revive. The finished stamp drops on purpose: a
        // previous generation's turn proves nothing about this one.
        for key in [
            super::coordination::MANAGER_ROLE,
            super::coordination::PARKED,
            super::coordination::UNOWNED,
        ] {
            if let Some(value) = previous.field(key) {
                let value = value.clone();
                self.set_field(key, Some(value));
            }
        }
        self.set_field(super::coordination::FINISHED, None);
    }

    /// Whether this record is the generation `token` names, or a revival of it.
    pub(super) fn answers_to(&self, token: &str) -> bool {
        self.token == token || self.former_tokens().iter().any(|former| former == token)
    }

    /// The pinned process whose descendants act for this agent: its harness, else the runtime
    /// process a pane adapter pins.
    pub(super) fn acting_process(&self) -> Option<&CustomProcessIdentity> {
        self.harness_identity
            .as_ref()
            .or(self.custom_process_identity.as_ref())
            .filter(|identity| identity.valid())
    }
}

/// One agent as control decisions see it. Role and parking stay
/// orthogonal facts rather than one node class, because a parked
/// manager is exactly the case one class can't say. Lifecycle and
/// the finished stamp also stay apart from `reachable`, which the
/// watcher overrides for one pass when a harness can't be reached:
/// a lane nobody could probe this pass hasn't finished anything.
#[derive(Clone, Debug)]
pub(crate) struct ControlNode {
    /// Registered name.
    pub(crate) name: String,
    /// Current token.
    pub(crate) token: String,
    /// Earlier tokens, from revives.
    pub(crate) former_tokens: Vec<String>,
    /// The agent's controller edge, if any.
    pub(crate) managed_by: Option<Edge>,
    /// Whether a `managed_by` value stands but doesn't decode.
    pub(crate) managed_by_malformed: bool,
    /// The recorded creator, which a creation edge is judged by.
    pub(crate) created_by: Option<Edge>,
    /// Record lifecycle, raw.
    pub(crate) lifecycle: String,
    /// Decoded manager role; malformed or newer reads as absent.
    pub(crate) manager_role: Option<ManagerRole>,
    /// Decoded park; malformed or newer reads as absent.
    pub(crate) parked: Option<Parked>,
    /// Decoded deliberate-unowned marker.
    pub(crate) unowned: Option<Unowned>,
    /// Decoded finished stamp.
    pub(crate) finished: Option<Finished>,
    /// A departure marker names this node's current token exactly.
    pub(crate) departing: bool,
    /// The record says standing. Only record standing counts,
    /// since a tree reader can't see a watcher flag.
    pub(crate) standing: bool,
    /// The snapshot instant parking expiry is judged at.
    pub(crate) now: f64,
    /// Whether the agent can take a notice: its record says running or starting and its
    /// harness was reachable when last probed.
    pub(crate) reachable: bool,
}

impl ControlNode {
    pub(crate) fn answers_to(&self, token: &str) -> bool {
        self.token == token || self.former_tokens.iter().any(|former| former == token)
    }

    /// Running or starting on the record, whatever a probe said.
    pub(crate) fn live(&self) -> bool {
        matches!(self.lifecycle.as_str(), "running" | "starting")
    }

    /// A terminal lifecycle. An archived lane has no live record,
    /// so no node carries that case.
    pub(crate) fn terminal(&self) -> bool {
        matches!(
            self.lifecycle.as_str(),
            "stopping" | "stopped" | "launch_failed"
        )
    }

    /// Finished as the tree judges it. Designation wins over a
    /// stamp, though never over a terminal lifecycle or departure.
    pub(crate) fn finished_for(&self, designated: Option<&str>) -> bool {
        self.terminal()
            || (self.finished.is_some() && !self.standing && Some(self.name.as_str()) != designated)
    }

    pub(crate) fn park_overdue(&self) -> bool {
        self.parked
            .as_ref()
            .is_some_and(|parked| self.now >= parked.review_at)
    }

    /// Why this lane can't hold reports, when it can't. Writers
    /// print this by name; the derivation rolls its span up.
    ///
    /// Designation wins over a declined or revoked role as it wins
    /// over a stamp, because a root that held nothing would leave
    /// its rewired reports unclassified with no remedy: `manage
    /// --by` would refuse it and `manager grant` refuses the
    /// coordinator itself. The state stays on the record rather
    /// than clearing, so a later root move finds a declined
    /// previous coordinator still declined and makes it no
    /// preservation grant. Departing, parked, and terminal still
    /// hold nothing, root included.
    pub(crate) fn holds_nothing(&self, designated: Option<&str>) -> Option<&'static str> {
        if self.departing {
            Some("departing")
        } else if self.parked.is_some() {
            Some("parked")
        } else if self.finished_for(designated) {
            Some("finished")
        } else if Some(self.name.as_str()) == designated {
            None
        } else if self
            .manager_role
            .as_ref()
            .is_some_and(|role| role.state == "declined")
        {
            Some("declined")
        } else if self
            .manager_role
            .as_ref()
            .is_some_and(|role| role.state == "revoked")
        {
            Some("revoked")
        } else {
            None
        }
    }
}

/// Every record as a control node at one snapshot instant, with
/// the departure markers that snapshot read. A simulation and the
/// tree it prints therefore judge parking expiry at the same time.
pub(super) fn control_nodes_at(
    records: &[AgentRecord],
    departures: &Departures,
    now: f64,
) -> Vec<ControlNode> {
    records
        .iter()
        .map(|record| ControlNode {
            name: record.name.clone(),
            token: record.token.clone(),
            former_tokens: record.former_tokens(),
            managed_by: record.edge(MANAGED_BY),
            managed_by_malformed: record.edge_malformed(MANAGED_BY),
            created_by: record.edge(CREATED_BY),
            lifecycle: record.lifecycle.clone(),
            manager_role: record.manager_role(),
            parked: record.parked(),
            unowned: record.unowned(),
            finished: record.finished(),
            departing: departures.names_current_token(&record.token),
            standing: record.standing(),
            now,
            reachable: matches!(record.lifecycle.as_str(), "running" | "starting"),
        })
        .collect()
}

/// The designation of `registry` and the record it names now, found
/// by token so a rename or revive keeps it. The designation is read
/// privately ([`read_designation`]): a loose, linked or foreign
/// designation file is an error here, which best-effort readers
/// answer as no designation.
pub(super) fn designated_record_from(
    registry: &Path,
    records: &[AgentRecord],
) -> Result<Option<(Designation, Option<AgentRecord>)>> {
    let Some(designation) = read_designation(registry)? else {
        return Ok(None);
    };
    let current = records
        .iter()
        .find(|record| record.name == designation.name && record.answers_to(&designation.token))
        .or_else(|| {
            records
                .iter()
                .find(|record| record.answers_to(&designation.token))
        })
        .cloned();
    Ok(Some((designation, current)))
}

/// One readable record as a registry-only reader sees it: the fields
/// a listing renders, with its edges already decoded by the control
/// tree's rules (a malformed edge, proof-less included, is absent).
#[derive(Clone, Debug)]
pub(crate) struct ReadableAgent {
    /// Registered name.
    pub(crate) name: String,
    /// Current token.
    pub(crate) token: String,
    /// Earlier tokens, from revives.
    pub(crate) former_tokens: Vec<String>,
    /// Recorded lifecycle.
    pub(crate) lifecycle: String,
    /// Recorded harness kind.
    pub(crate) harness: String,
    /// Declared launch model, when recorded.
    pub(crate) model: Option<String>,
    /// Model the harness itself recorded, when captured.
    pub(crate) resolved_model: Option<String>,
    /// Per-agent model override, when recorded.
    pub(crate) model_override: Option<String>,
    /// Launch profile name, when selected.
    pub(crate) profile: Option<String>,
    /// The record's `role` mark, when it carries one.
    pub(crate) record_role: Option<String>,
    /// Recorded working directory.
    pub(crate) cwd: String,
    /// Recorded pane, when it has one.
    pub(crate) pane_id: Option<String>,
    /// When the record was created, Unix seconds.
    pub(crate) created_at: f64,
    /// The well-formed `managed_by` edge, when one is recorded.
    pub(crate) managed_by: Option<Edge>,
    /// Whether a `managed_by` value is recorded but is not a
    /// well-formed edge, a proof-less one included (#3127).
    pub(crate) managed_by_malformed: bool,
    /// The `created_by` edge's agent, when one is recorded.
    pub(crate) created_by: Option<String>,
    /// The explicit pinned flag, when the record carries one.
    pub(crate) pinned_explicit: Option<bool>,
    /// What the agent is for, when recorded.
    pub(crate) purpose: Option<String>,
    /// Role-effective control note.
    pub(crate) control: String,
    /// A departure marker names this agent's current token exactly.
    pub(crate) departing: bool,
    /// Whether the lane spends a direct-report span, a fact about
    /// the lane rather than about where display hung it.
    pub(crate) counting: bool,
    /// Recorded resolved manager, when the edge rolled up from one.
    pub(crate) recorded_parent: Option<String>,
    /// The finished stamp the record carries, when it carries a
    /// well-formed one. A record fact rather than a tree claim, so
    /// it stands even where malformed departure markers made this
    /// view refuse its parents: those markers can't make a stamp
    /// the record plainly carries go away.
    pub(crate) finished: Option<Finished>,
}

/// A registry's control tree as a reader with no manager sees it:
/// the readable agents, the designated coordinator's current name,
/// and each agent's resolved `managed_by` parent. The same inputs
/// the control tree and the ordering facts read, so a registry-only
/// listing (the chat bridge's `!who`) agrees with `agentctl tree`.
#[derive(Clone, Debug, Default)]
pub(crate) struct RegistryTreeView {
    /// The readable agents, by name.
    pub(crate) agents: Vec<ReadableAgent>,
    /// The designated coordinator's current name, when the private
    /// designation resolves to a readable record.
    pub(crate) designated: Option<String>,
    /// The validated designation's recorded name and token, even when
    /// no readable record answers to it (#2841).
    pub(crate) designation: Option<(String, String)>,
    /// Canonical registry path edges must name to resolve here.
    pub(crate) registry: PathBuf,
    /// Child -> role-effective parent.
    pub(crate) parents: BTreeMap<String, String>,
    /// Malformed departure markers, when this view couldn't trust them.
    pub(crate) departure_error: Option<String>,
}

/// [`RegistryTreeView`] of `registry`, best-effort: an unreadable
/// registry yields an empty view rather than an error, and an
/// invalid designation designates nobody.
pub(crate) fn registry_tree_view(registry: &Path) -> RegistryTreeView {
    let Ok(records) = readable_records_at(registry) else {
        return RegistryTreeView::default();
    };
    let designation = designated_record_from(registry, &records).ok().flatten();
    let designated = designation
        .as_ref()
        .and_then(|(_, record)| record.as_ref().map(|record| record.name.clone()));
    let designation = designation.map(|(designation, _)| (designation.name, designation.token));
    let departures = super::coordination::read_departures(registry);
    // The error rides into chat, so each path arrives escaped the
    // way the unchecked-bridge rows do, plus its markdown: debug
    // quoting covers a newline or control in a filename, and the
    // backslashes cover the emphasis and link characters a name
    // could otherwise open in the footnote around it.
    let departure_error = (!departures.malformed.is_empty()).then(|| {
        let escaped: Vec<String> = departures
            .malformed
            .iter()
            .map(|path| {
                let mut out = String::new();
                for ch in format!("{path:?}").chars() {
                    if matches!(ch, '*' | '_' | '~' | '`' | '[' | ']' | '<' | '>' | '|') {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out
            })
            .collect();
        format!("malformed departure marker(s) {}", escaped.join(", "))
    });
    let nodes = control_nodes_at(&records, &departures, unix_seconds());
    let registry_path = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
    let tree = effective_tree(&nodes, &registry_path, designated.as_deref());
    // A corrupt marker can't be told from a departure, so this
    // reader claims nothing of the tree it refused: no parents,
    // and per agent no edge, control note, departing flag,
    // counting, or recorded manager either. Blanking only the
    // parents let a detail view name the recorded manager directly
    // above a footnote saying the chart claims none, and let a
    // lane chart as departing off a valid marker beside a
    // malformed one. The audit is the one exception.
    let trusted = departure_error.is_none();
    let parents = if departure_error.is_some() {
        BTreeMap::new()
    } else {
        tree.parents
            .iter()
            .filter_map(|(n, p)| p.clone().map(|p| (n.clone(), p)))
            .collect()
    };
    let agents = records
        .iter()
        .map(|record| ReadableAgent {
            name: record.name.clone(),
            token: record.token.clone(),
            former_tokens: record.former_tokens(),
            lifecycle: record.lifecycle.clone(),
            harness: record.harness.clone(),
            model: record.model.clone(),
            resolved_model: record.resolved_model.clone(),
            model_override: record.model_override.clone(),
            profile: record.profile.clone(),
            record_role: record.record_role(),
            cwd: record.cwd.clone(),
            pane_id: record.pane_id.clone(),
            created_at: record.created_at,
            managed_by: trusted.then(|| record.edge(MANAGED_BY)).flatten(),
            managed_by_malformed: trusted && record.edge_malformed(MANAGED_BY),
            created_by: record.edge(CREATED_BY).map(|edge| edge.agent),
            pinned_explicit: record.pinned_explicit(),
            purpose: record.purpose(),
            control: if trusted {
                tree.notes
                    .get(&record.name)
                    .copied()
                    .unwrap_or("unmanaged")
                    .to_owned()
            } else {
                "unknown".to_owned()
            },
            departing: trusted && tree.departing.get(&record.name).copied().unwrap_or(false),
            counting: trusted && tree.counts(&record.name),
            recorded_parent: trusted
                .then(|| tree.raw.get(&record.name).cloned().flatten())
                .flatten(),
            finished: record.finished(),
        })
        .collect();
    RegistryTreeView {
        agents,
        designated,
        designation,
        registry: registry_path,
        parents,
        departure_error,
    }
}

/// How completely one registry read saw the registered records
/// (#3056 chat-binding-health). `Missing` may be claimed only from
/// `Ok`: a corrupt record is not proof an agent was deleted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RegistryCompleteness {
    /// Every registered record read and validated.
    Ok,
    /// The registry listed, but at least one record did not read
    /// (corrupt, loose, or gone between the list and its read).
    Partial,
    /// No registry could be read at all: absent, not private, or
    /// uninspectable. Absence is unavailable here, not an empty
    /// fleet, so a reader pointed at the wrong place claims nobody
    /// missing.
    Unavailable,
}

/// One record as binding health needs it: identity and record state
/// only, none of the tree's display, parent, or ordering facts.
#[derive(Clone, Debug)]
pub(crate) struct BindingRegistryAgent {
    /// Registered name.
    pub name: String,
    /// Current generation token. Never published raw by the caller.
    pub token: String,
    /// Earlier tokens, from revives.
    pub former_tokens: Vec<String>,
    /// Recorded lifecycle, raw.
    pub lifecycle: String,
    /// Recorded adapter, harness, and paused flag, for the
    /// watcher's internal kind and route proof (#3059). Binding
    /// health publishes none of them.
    pub adapter: String,
    pub harness: String,
    pub paused: bool,
    /// Recorded pane, if any, so bound readers can refuse a screen
    /// two records claim (#3073). Binding health publishes it not.
    pub pane_id: Option<String>,
}

/// One narrow binding-health registry read: completeness, the
/// readable records, and the record a live target alias reaches.
#[derive(Clone, Debug)]
pub(crate) struct BindingRegistry {
    /// How completely the registered records read.
    pub completeness: RegistryCompleteness,
    /// The readable records, in registered-name order.
    pub agents: Vec<BindingRegistryAgent>,
    /// The record the configured target's live rename alias
    /// reaches. `None` when the target is a registered name, the
    /// registry is unavailable, or no live alias proves a record,
    /// so the caller keeps missing or unknown by completeness.
    pub alias_target: Option<BindingRegistryAgent>,
    /// Every registered name, readable or not, so a per-target
    /// alias question never follows a registered name (#3059).
    pub names: Vec<String>,
}

impl BindingRegistry {
    /// The record `target` resolves to in this snapshot: its own
    /// registered record, else its live rename alias at
    /// `as_of_millis`. An unavailable registry resolves nothing.
    pub(crate) fn record(
        &self,
        registry: &Path,
        target: &str,
        as_of_millis: u64,
    ) -> Option<BindingRegistryAgent> {
        if self.completeness == RegistryCompleteness::Unavailable {
            return None;
        }
        if let Some(agent) = self.agents.iter().find(|agent| agent.name == target) {
            return Some(agent.clone());
        }
        if self.names.iter().any(|name| name == target) {
            return None;
        }
        live_alias_target(registry, target, as_of_millis, &self.agents)
    }
}

/// The record `requested`'s live rename alias reaches at
/// `as_of_millis`, read-only (#3059 chat-bridge-down-alert, the
/// #3057 vibe-talk-binding-health producer slice): the walk
/// `resolve_alias` makes for `chat run` and `chat health`, under
/// the shared chain bound, with every refusal there read as no
/// live alias here. An expired alias (the expiry instant itself
/// is expired), one that cannot be read, a chain that changes
/// generation token, and a chain back to `requested` prove
/// nothing. The chain must end at a readable record whose
/// *current* token is the chain's one token: a former token is a
/// replaced or revived generation, as the resolving walk refuses
/// it. Nothing is pruned, as that walk prunes an expired alias,
/// no lock is taken, and error text is dropped. Expiry is judged
/// at the document's own time, so one document never mixes two
/// clocks.
fn live_alias_target(
    registry: &Path,
    requested: &str,
    as_of_millis: u64,
    agents: &[BindingRegistryAgent],
) -> Option<BindingRegistryAgent> {
    if name(requested).is_err() {
        return None;
    }
    let now = as_of_millis as f64 / 1_000.0;
    let mut current = requested.to_owned();
    let mut token: Option<String> = None;
    for _ in 0..ALIAS_CHAIN_LIMIT {
        let alias = match read_alias_at(registry, &current) {
            Ok(Some(alias)) => alias,
            Ok(None) => break,
            Err(_) => return None,
        };
        if alias.expired(now) {
            return None;
        }
        match &token {
            None => token = Some(alias.token.clone()),
            Some(kept) if kept != &alias.token => return None,
            Some(_) => {}
        }
        current = alias.new;
    }
    let token = token?;
    if current == requested {
        return None;
    }
    agents
        .iter()
        .find(|agent| agent.name == current && agent.token == token)
        .cloned()
}

/// The narrow binding-health registry read (#3056): the same strict
/// per-record read as the tree, in registered-name order, with the
/// completeness the tree view discards. A configured `target` that
/// is not a registered name then follows its live rename alias
/// read-only, so a bridge `chat run` serves through a kept old name
/// is not called missing; a registered name is never followed,
/// readable or not, so a corrupt target record stays unknown
/// rather than borrowing an alias beside it. Alias trouble changes
/// no completeness, which is about the records: an expired or
/// broken alias keeps missing on a complete read and unknown on a
/// partial one, and a partial read that can read the alias's end
/// record still proves it. An unavailable registry reads no alias
/// at all. Error text is dropped, so no path or record words can
/// reach a published document. `target` is the configured bridge
/// target and the document time; `None` reads no alias, for a
/// caller judging the registered records alone.
pub(crate) fn binding_registry(registry: &Path, target: Option<(&str, u64)>) -> BindingRegistry {
    let mut read = binding_registry_snapshot(registry);
    // Registered names, not the readable records, decide the
    // follow: a target whose own record did not read is registered
    // still, and its health is unknown, never an alias's. `None`
    // is the snapshot alone, so thread rebind never follows one.
    read.alias_target = target
        .filter(|_| read.completeness != RegistryCompleteness::Unavailable)
        .filter(|(target, _)| !read.names.iter().any(|registered| registered == target))
        .and_then(|(target, as_of_millis)| {
            live_alias_target(registry, target, as_of_millis, &read.agents)
        });
    read
}

/// [`binding_registry`] without a target (#3059): one snapshot a
/// watcher pass asks per bridge and per route candidate, through
/// [`BindingRegistry::record`], instead of one registry read each.
/// Its `alias_target` is always `None`; a per-target question is
/// [`BindingRegistry::record`]'s, never a field read.
pub(crate) fn binding_registry_snapshot(registry: &Path) -> BindingRegistry {
    let unavailable = || BindingRegistry {
        completeness: RegistryCompleteness::Unavailable,
        agents: Vec::new(),
        alias_target: None,
        names: Vec::new(),
    };
    if matches!(
        fs::symlink_metadata(registry),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    ) {
        return unavailable();
    }
    let Ok(names) = registered_names_at(registry) else {
        return unavailable();
    };
    let mut agents = Vec::with_capacity(names.len());
    let mut complete = true;
    for name in &names {
        match read_record_at(registry, name) {
            Ok(record) => {
                // A bad former-token shape keeps the readable
                // current token, but the read is partial: no
                // unmatched token may be called missing.
                let former_tokens = record.former_tokens_checked().unwrap_or_else(|| {
                    complete = false;
                    record.former_tokens()
                });
                agents.push(BindingRegistryAgent {
                    name: record.name.clone(),
                    token: record.token.clone(),
                    former_tokens,
                    lifecycle: record.lifecycle.clone(),
                    adapter: record.adapter.clone(),
                    harness: record.harness.clone(),
                    paused: record.paused,
                    pane_id: record.pane_id.clone(),
                });
            }
            Err(_) => complete = false,
        }
    }
    BindingRegistry {
        completeness: if complete {
            RegistryCompleteness::Ok
        } else {
            RegistryCompleteness::Partial
        },
        agents,
        alias_target: None,
        names,
    }
}

/// One registered record by its exact name, for a bound reader checking
/// the generation it resolved before and after a transcript read (#3073).
/// No alias is followed: a rename during a poll fails the check, that
/// poll captures nothing, and the next sync moves the reader by token.
/// An unreadable or absent record is `None`, never a guess.
pub(crate) fn binding_registry_agent(registry: &Path, name: &str) -> Option<BindingRegistryAgent> {
    let record = read_record_at(registry, name).ok()?;
    (record.name == name).then(|| BindingRegistryAgent {
        name: record.name.clone(),
        token: record.token.clone(),
        former_tokens: record.former_tokens(),
        lifecycle: record.lifecycle.clone(),
        adapter: record.adapter.clone(),
        harness: record.harness.clone(),
        paused: record.paused,
        pane_id: record.pane_id.clone(),
    })
}

/// The node `edge` names among `nodes`, when the edge belongs to `registry`.
pub(super) fn resolve<'n>(
    nodes: &'n [ControlNode],
    registry: &Path,
    edge: &Edge,
) -> Option<&'n ControlNode> {
    if Path::new(&edge.registry) != registry {
        return None;
    }
    nodes
        .iter()
        .find(|node| node.name == edge.agent && node.answers_to(&edge.token))
        .or_else(|| nodes.iter().find(|node| node.answers_to(&edge.token)))
}

/// Whom to tell about `agent`: the nearest reachable ancestor in
/// the role-effective tree, else the designated coordinator as the
/// sink, else `None`. Reachability stays separate from authority,
/// so a manager nobody could probe this pass keeps its reports
/// while this walk skips past it for one notice.
pub(crate) fn controller_of(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    agent: &str,
) -> Option<String> {
    nodes.iter().find(|node| node.name == agent)?;
    let tree = effective_tree(nodes, registry, designated);
    // No depth bound here either. The seen set is what ends a
    // cycle, and a cycle then falls back to the designated sink
    // below, exactly as a chain that simply ends does.
    let mut seen = BTreeSet::from([agent.to_owned()]);
    let mut current = tree.parents.get(agent).cloned().flatten();
    while let Some(name) = current {
        if !seen.insert(name.clone()) {
            break;
        }
        if nodes
            .iter()
            .find(|node| node.name == name)
            .is_some_and(|node| node.reachable)
        {
            return Some(name);
        }
        current = tree.parents.get(&name).cloned().flatten();
    }
    designated
        .filter(|designated| *designated != agent)
        .map(str::to_owned)
}

/// The parent of `node` by its recorded `managed_by` edge only.
/// This is an annotation on the effective tree, never its shape.
fn tree_parent<'n>(
    nodes: &'n [ControlNode],
    registry: &Path,
    node: &ControlNode,
) -> Option<&'n ControlNode> {
    node.managed_by
        .as_ref()
        .and_then(|edge| resolve(nodes, registry, edge))
        .filter(|parent| parent.name != node.name)
}

/// The current explicit grant `node` holds, judged where the
/// registry exists. The recorded root is provenance, so a changed
/// coordinator doesn't stale it; a grant naming another registry,
/// or root or granter tokens two records answer to, isn't current.
pub(crate) fn current_grant<'n>(
    nodes: &[ControlNode],
    registry: &Path,
    node: &'n ControlNode,
) -> Option<&'n ManagerRole> {
    let role = node.manager_role.as_ref().filter(|role| role.granted())?;
    let root = role.root.as_ref()?;
    if Path::new(&root.registry) != registry {
        return None;
    }
    let ambiguous = |token: &str| nodes.iter().filter(|n| n.answers_to(token)).count() > 1;
    if ambiguous(&root.token) {
        return None;
    }
    if role
        .proof
        .get("token")
        .and_then(Value::as_str)
        .is_some_and(ambiguous)
    {
        return None;
    }
    Some(role)
}

/// Whether `node`'s recorded edge to `manager` is the edge its
/// creation proved: ancestry proof, and a `created_by` in this
/// registry naming a token that same manager record answers to.
/// Creation authority is edge-scoped, so this trusts one helper
/// and grants its creator nothing over anyone else.
pub(crate) fn is_creation_edge(node: &ControlNode, manager: &ControlNode, registry: &Path) -> bool {
    node.managed_by
        .as_ref()
        .is_some_and(|edge| edge.proof == PROOF_ANCESTRY)
        && node.created_by.as_ref().is_some_and(|edge| {
            Path::new(&edge.registry) == registry && manager.answers_to(&edge.token)
        })
}

/// What authorizes `node`'s recorded edge to `manager`, or `None`
/// when nobody did. A declined, revoked, parked, finished, or
/// departing manager authorizes nothing, creation edges included.
pub(crate) fn edge_authority(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    node: &ControlNode,
    manager: &ControlNode,
) -> Option<&'static str> {
    if manager.holds_nothing(designated).is_some() {
        return None;
    }
    if Some(manager.name.as_str()) == designated {
        Some("coordinator")
    } else if current_grant(nodes, registry, manager).is_some() {
        Some("grant")
    } else if is_creation_edge(node, manager, registry) {
        Some("creation")
    } else {
        None
    }
}

/// The one role-effective tree every consumer reads.
///
/// `raw` keeps the recorded resolved parents as annotations.
/// `parents` is the shape: the coordinator has none, a parked lane
/// sits on the coordinator's list, and everyone else walks the
/// recorded chain skipping unauthorized edges to the first
/// authorized manager not already on the walk. A walk that ends,
/// leaves the registry, or closes on itself leaves the lane
/// parentless; a deterministic cut then settles a cycle the
/// authorized edges themselves form, and every remaining
/// parentless agent hangs under the coordinator. Counting is a
/// fact about the lane, not about where display hung it, and
/// departing is a flag beside the note because a departing lane
/// can also be parked or on a cycle.
#[derive(Clone, Debug, Default)]
pub(crate) struct EffectiveTree {
    pub(crate) raw: BTreeMap<String, Option<String>>,
    pub(crate) parents: BTreeMap<String, Option<String>>,
    pub(crate) notes: BTreeMap<String, &'static str>,
    pub(crate) counting: BTreeMap<String, bool>,
    pub(crate) departing: BTreeMap<String, bool>,
    /// Whether the recorded edge itself was authorized.
    pub(crate) authorized: BTreeMap<String, bool>,
    /// Authority of the recorded edge, when it had any.
    pub(crate) recorded_authority: BTreeMap<String, Option<&'static str>>,
    /// Authority of the edge that won the roll-up walk. An assigned
    /// pin needs more than `creation` here.
    pub(crate) authority: BTreeMap<String, Option<&'static str>>,
}

impl EffectiveTree {
    /// Where the tree hangs `name`: placement, display fallback
    /// included. The tree, tab order, `children_count`, and notice
    /// routing read this, because a lane nobody proved still needs
    /// somewhere to sit and somebody to tell.
    pub(crate) fn parent(&self, name: &str) -> Option<&str> {
        self.parents.get(name).and_then(|p| p.as_deref())
    }
    /// The parent somebody proved, or `None` where placement is
    /// only the root fallback. A resolved in-registry edge (the
    /// unclassified roll-up and the cycle cut included), a
    /// deliberate-unowned marker, and a park each prove the parent
    /// the derivation landed on; a free-floating, stale-token,
    /// foreign-registry, malformed-edge, or self-edge lane proves
    /// nobody, however the tree hangs it. Broadcasts, team
    /// restarts, and standing read this rather than [`Self::parent`],
    /// since hanging under the coordinator was never a report
    /// anybody proved, and the cap narrows it once more through
    /// [`Self::counts`].
    pub(crate) fn proved_parent(&self, name: &str) -> Option<&str> {
        if matches!(
            self.notes.get(name).copied(),
            Some("unmanaged" | "manager-not-here")
        ) {
            return None;
        }
        self.parent(name)
    }
    pub(crate) fn counts(&self, name: &str) -> bool {
        self.counting.get(name).copied().unwrap_or(false)
    }
    fn ancestors_by(
        &self,
        name: &str,
        parent: impl for<'a> Fn(&'a Self, &str) -> Option<&'a str>,
    ) -> Vec<String> {
        // One seen set per walk, seeded with the lane itself, and
        // no depth bound. A cycle therefore yields the distinct
        // ancestors before the first repeat, however long a real
        // chain above the lane happens to be.
        let mut out = Vec::new();
        let mut seen = BTreeSet::from([name.to_owned()]);
        let mut current = parent(self, name).map(str::to_owned);
        while let Some(next) = current {
            if !seen.insert(next.clone()) {
                break;
            }
            current = parent(self, &next).map(str::to_owned);
            out.push(next);
        }
        out
    }
    /// Effective ancestors, nearest first, cycle-safe.
    pub(crate) fn ancestors(&self, name: &str) -> Vec<String> {
        self.ancestors_by(name, Self::parent)
    }
    /// Proved ancestors, nearest first, cycle-safe: the chain
    /// ends where proof does, so a fallback root never appears.
    pub(crate) fn proved_ancestors(&self, name: &str) -> Vec<String> {
        self.ancestors_by(name, Self::proved_parent)
    }
    /// Effective descendants after the cycle cut.
    pub(crate) fn descendant_set(&self, name: &str) -> BTreeSet<String> {
        self.parents
            .keys()
            .filter(|other| {
                other.as_str() != name && self.ancestors(other).iter().any(|a| a == name)
            })
            .cloned()
            .collect()
    }
}

/// [`EffectiveTree`] of `nodes`. Callers keep `nodes` in name order,
/// as records arrive, so the first sorted authorized cycle member
/// is the one cut.
pub(crate) fn effective_tree(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
) -> EffectiveTree {
    // A designation naming no node roots nothing.
    let designated = designated.filter(|root| nodes.iter().any(|n| n.name == *root));
    let mut raw = BTreeMap::new();
    let mut recorded_authority = BTreeMap::new();
    for node in nodes {
        let parent = tree_parent(nodes, registry, node);
        raw.insert(node.name.clone(), parent.map(|p| p.name.clone()));
        recorded_authority.insert(
            node.name.clone(),
            parent.and_then(|manager| edge_authority(nodes, registry, designated, node, manager)),
        );
    }
    let mut parents: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut authority: BTreeMap<String, Option<&'static str>> = BTreeMap::new();
    let mut notes: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut counting = BTreeMap::new();
    let mut departing = BTreeMap::new();
    for node in nodes {
        departing.insert(node.name.clone(), node.departing);
        let resolved = raw.get(&node.name).is_some_and(Option::is_some);
        let note = if node.parked.is_some() {
            if node.park_overdue() {
                "parked-overdue"
            } else {
                "parked"
            }
        } else if resolved {
            if recorded_authority
                .get(&node.name)
                .is_some_and(Option::is_some)
            {
                "managed"
            } else {
                "unclassified"
            }
        } else if node.unowned.is_some() {
            "unowned"
        } else if node.managed_by.is_some() {
            "manager-not-here"
        } else {
            "unmanaged"
        };
        notes.insert(node.name.clone(), note);
        counting.insert(
            node.name.clone(),
            node.live()
                && Some(node.name.as_str()) != designated
                && if node.parked.is_some() {
                    // Expiry changes the counting, not the ownership.
                    node.park_overdue()
                } else {
                    resolved || node.unowned.is_some()
                },
        );
        if Some(node.name.as_str()) == designated {
            parents.insert(node.name.clone(), None);
            authority.insert(node.name.clone(), None);
            continue;
        }
        if node.parked.is_some() {
            // Parking wins over an edge an older build may have
            // written beside the park.
            parents.insert(node.name.clone(), designated.map(str::to_owned));
            authority.insert(node.name.clone(), designated.map(|_| "coordinator"));
            continue;
        }
        // The roll-up walks until an authorized manager, the end
        // of the recorded chain, or a name this walk has already
        // seen. That last case is a nominal cycle, and it finds
        // nobody, so the coordinator fallback below claims the
        // lane for display under its standing note. A depth bound
        // used to cut a long nominal chain short at 64 edges,
        // which stranded a lane whose granted ancestor was real
        // and merely far away.
        let mut seen = BTreeSet::from([node.name.clone()]);
        let mut current = node;
        let mut found = None;
        while let Some(manager) = tree_parent(nodes, registry, current) {
            if seen.contains(&manager.name) {
                break;
            }
            if let Some(kind) = edge_authority(nodes, registry, designated, current, manager) {
                found = Some((manager.name.clone(), kind));
                break;
            }
            seen.insert(manager.name.clone());
            current = manager;
        }
        authority.insert(node.name.clone(), found.as_ref().map(|(_, kind)| *kind));
        parents.insert(node.name.clone(), found.map(|(name, _)| name));
    }
    // A cycle the authorized edges themselves form, cut only at a
    // walked node that's itself on it. One that merely leads into
    // a cycle keeps its parent, and the note keeps explaining the
    // counting for a parked or departing lane.
    for node in nodes {
        let mut seen = BTreeSet::from([node.name.clone()]);
        let mut current = parents.get(&node.name).cloned().flatten();
        while let Some(name) = current {
            if !seen.insert(name.clone()) {
                if name == node.name {
                    parents.insert(node.name.clone(), None);
                    if node.parked.is_none() {
                        notes.insert(node.name.clone(), "cycle");
                    }
                }
                break;
            }
            current = parents.get(&name).cloned().flatten();
        }
    }
    if let Some(root) = designated {
        parents.insert(root.to_owned(), None);
        for (name, parent) in parents.iter_mut() {
            if parent.is_none() && name != root {
                *parent = Some(root.to_owned());
            }
        }
    }
    let authorized = recorded_authority
        .iter()
        .map(|(name, kind)| (name.clone(), kind.is_some()))
        .collect();
    EffectiveTree {
        raw,
        parents,
        notes,
        counting,
        departing,
        authorized,
        recorded_authority,
        authority,
    }
}

/// The one eligibility predicate stop, finish, revive, and org
/// pins share: the coordinator or a current grant holder who
/// isn't parked, finished, departing, or terminal, and who isn't
/// the departing lane, a report being moved, or a descendant of
/// either in the simulated tree after its cycle cut. A creator
/// holding a lane only by creation isn't eligible, because an
/// assigned edge to it would destroy the proof that worked.
pub(crate) fn eligible_destination(
    nodes: &[ControlNode],
    tree: &EffectiveTree,
    registry: &Path,
    designated: Option<&str>,
    candidate: &str,
    departing: Option<&str>,
    moving: &[String],
) -> bool {
    let Some(node) = nodes.iter().find(|n| n.name == candidate) else {
        return false;
    };
    if node.holds_nothing(designated).is_some() || node.terminal() {
        return false;
    }
    // An ambiguous destination isn't eligible: two records
    // answering to its current token decide nothing safely.
    if nodes.iter().filter(|n| n.answers_to(&node.token)).count() > 1 {
        return false;
    }
    if Some(candidate) != designated && current_grant(nodes, registry, node).is_none() {
        return false;
    }
    let mut excluded: BTreeSet<String> = moving.iter().cloned().collect();
    if let Some(departing) = departing {
        excluded.insert(departing.to_owned());
    }
    for name in excluded.clone() {
        excluded.extend(tree.descendant_set(&name));
    }
    !excluded.contains(candidate)
}

/// Where one report goes when its manager leaves: an eligible
/// destination, or the deliberate-unowned marker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RehomeDestination {
    Manager(String),
    Unowned,
}

/// Choose a report's destination over a tree already simulated
/// with the departing lane finished or removed. `chain` is the
/// candidate ancestors nearest first, the resolved node itself
/// included for an archived repeat; an eligible coordinator is
/// the fallback, then the marker. Rewrites never refuse for the cap.
pub(crate) fn rehome_destination(
    nodes: &[ControlNode],
    tree: &EffectiveTree,
    registry: &Path,
    designated: Option<&str>,
    chain: &[String],
    departing: Option<&str>,
    report: &str,
) -> RehomeDestination {
    let moving = [report.to_owned()];
    for candidate in chain.iter().map(String::as_str).chain(designated) {
        if eligible_destination(
            nodes, tree, registry, designated, candidate, departing, &moving,
        ) {
            return RehomeDestination::Manager(candidate.to_owned());
        }
    }
    RehomeDestination::Unowned
}

/// The proved chain above `agent`, nearest first. Skip-level marks
/// deliberately don't keep the recorded chain: a header naming a
/// nominal manager would be the original lie smaller. The root
/// fallback isn't in it either, so standing, the lean hook's own
/// lanes, and skip-level marks never claim a lane display merely
/// hung somewhere; notice routing keeps its sink through
/// [`controller_of`] instead.
pub(crate) fn manager_chain(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    agent: &str,
) -> Vec<String> {
    if !nodes.iter().any(|n| n.name == agent) {
        return Vec::new();
    }
    effective_tree(nodes, registry, designated).proved_ancestors(agent)
}

fn children_by(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    agent: &str,
    live_only: bool,
    parent: impl for<'a> Fn(&'a EffectiveTree, &str) -> Option<&'a str>,
) -> Vec<String> {
    let tree = effective_tree(nodes, registry, designated);
    let mut children: Vec<String> = nodes
        .iter()
        .filter(|node| node.name != agent)
        .filter(|node| !live_only || node.reachable)
        .filter(|node| parent(&tree, &node.name) == Some(agent))
        .map(|node| node.name.clone())
        .collect();
    children.sort();
    children
}

/// Direct children the tree hangs under `agent`, in name order,
/// display fallback included. This is `children_count`'s set, and
/// it isn't a span: the cap counts only the live subset
/// [`EffectiveTree::counts`] admits.
pub(crate) fn tree_children(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    agent: &str,
    live_only: bool,
) -> Vec<String> {
    children_by(
        nodes,
        registry,
        designated,
        agent,
        live_only,
        EffectiveTree::parent,
    )
}

/// Direct reports somebody proved `agent` holds, in name order:
/// [`tree_children`] without the fallback lanes. A parked lane
/// still answers to the coordinator here, because the park is
/// that coordinator's list; a broadcast or a team restart drops
/// parked lanes itself, since finished work takes neither.
pub(crate) fn proved_children(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    agent: &str,
    live_only: bool,
) -> Vec<String> {
    children_by(
        nodes,
        registry,
        designated,
        agent,
        live_only,
        EffectiveTree::proved_parent,
    )
}

/// The skip-level header value for a send from `sender` to `target`, when the
/// target is in the sender's own chain but not adjacent to it (#1904): an
/// ancestor that is not the direct manager, or a descendant that is not a
/// direct child. The value is `SENDER -> TARGET via INTERMEDIATE...`, with
/// the chain between them in sender-to-target order. Direct manager, direct
/// child, self, peer and unrelated sends get `None` and stay plain.
pub(crate) fn skip_level_value(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    sender: &str,
    target: &str,
) -> Option<String> {
    if sender == target {
        return None;
    }
    // Up: the target among the sender's managers.
    let up = manager_chain(nodes, registry, designated, sender);
    if let Some(position) = up.iter().position(|name| name == target) {
        if position == 0 {
            return None; // The direct manager: ordinary.
        }
        let via = up[..position].join(" -> ");
        return Some(format!("{sender} -> {target} via {via}"));
    }
    // Down: the sender among the target's managers.
    let down = manager_chain(nodes, registry, designated, target);
    if let Some(position) = down.iter().position(|name| name == sender) {
        if position == 0 {
            return None; // A direct child: ordinary.
        }
        let mut via: Vec<&str> = down[..position].iter().map(String::as_str).collect();
        via.reverse();
        return Some(format!("{sender} -> {target} via {}", via.join(" -> ")));
    }
    None
}

/// Order `names` so every agent comes after the agents above it in the role-effective tree:
/// the designated coordinator first, then by depth, then by name.
pub(crate) fn tree_order(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    names: &[String],
) -> Vec<String> {
    let tree = effective_tree(nodes, registry, designated);
    let depth = |name: &str| -> usize {
        if Some(name) == designated {
            0
        } else {
            tree.ancestors(name).len().max(1)
        }
    };
    let mut ordered: Vec<(usize, String)> = names.iter().map(|n| (depth(n), n.clone())).collect();
    ordered.sort();
    ordered.into_iter().map(|(_, name)| name).collect()
}

/// Every proved agent under `caller` at any depth, workers first
/// (deepest first, then name), for a team restart. Fallback lanes
/// stay out, since another team's lane hanging under the root for
/// display isn't this caller's to restart, and parked lanes stay
/// out too, since finished work is stopped or reviewed rather
/// than restarted with the team. Every lifecycle otherwise
/// stands, so the restart can name the stopped lanes it skipped.
pub(crate) fn descendants(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    caller: &str,
) -> Vec<String> {
    let tree = effective_tree(nodes, registry, designated);
    let mut found: Vec<(usize, String)> = nodes
        .iter()
        .filter(|n| n.name != caller && n.parked.is_none())
        .filter_map(|n| {
            tree.proved_ancestors(&n.name)
                .iter()
                .position(|a| a == caller)
                .map(|d| (d + 1, n.name.clone()))
        })
        .collect();
    found.sort_by(|(a, left), (b, right)| b.cmp(a).then_with(|| left.cmp(right)));
    found.into_iter().map(|(_, name)| name).collect()
}

fn read_designation(registry: &Path) -> Result<Option<Designation>> {
    let path = registry.join(DESIGNATION_FILE);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(format!("cannot inspect {}: {error}", path.display()))),
    }
    let value = agent::read_private_json(&path)?;
    let designation: Designation = serde_json::from_value(value)
        .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
    // An empty token designates nobody: it must not match a record
    // whose `former_tokens` happen to carry an empty string, as the
    // Python edition's designation read rejects it outright.
    if designation.schema != DESIGNATION_SCHEMA
        || name(&designation.name).is_err()
        || designation.token.is_empty()
        || !designation.set_at.is_finite()
    {
        return Err(fail(format!(
            "invalid {}: schema must be {DESIGNATION_SCHEMA}, name an agent, carry a token, and carry a finite set_at",
            path.display()
        )));
    }
    Ok(Some(designation))
}

/// The name in `registry`'s designation file, without resolving it to a
/// current record: the plain attribution fact a reader with no manager can
/// prove from the registry's own files (#2218).
pub(crate) fn designated_coordinator_name(registry: &Path) -> Option<String> {
    read_designation(registry)
        .ok()
        .flatten()
        .map(|designation| designation.name)
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Whether an `--registry` argument in `argv` names `registry`: a present
/// value must match (canonically, so a symlinked spelling still proves);
/// no `--registry` at all proves nothing against the registry, because the
/// process discovered the registry of the project it was started in (#2214).
fn argv_registry_matches(argv: &[String], registry: &Path) -> bool {
    let mut tokens = argv.iter();
    while let Some(token) = tokens.next() {
        if token == "--registry" {
            let Some(value) = tokens.next() else {
                return false;
            };
            let recorded = Path::new(value);
            let recorded = fs::canonicalize(recorded).unwrap_or_else(|_| recorded.to_path_buf());
            let own = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
            return recorded == own;
        }
        if let Some(value) = token.strip_prefix("--registry=") {
            let recorded = Path::new(value);
            let recorded = fs::canonicalize(recorded).unwrap_or_else(|_| recorded.to_path_buf());
            let own = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
            return recorded == own;
        }
    }
    true
}

/// Whether one foreground `argv` provably runs `agentctl console NAME` for
/// `registry` (#2214): the executable names agentctl, a `console` argument
/// is followed by the agent's name, and any `--registry` names this one.
fn argv_is_console_for(argv: &[String], agent_name: &str, registry: &Path) -> bool {
    let Some(argv0) = argv.first() else {
        return false;
    };
    let executable = argv0.rsplit('/').next().unwrap_or(argv0);
    if !executable.starts_with("agentctl") {
        return false;
    }
    argv.windows(2)
        .any(|pair| pair[0] == "console" && pair[1] == agent_name)
        && argv_registry_matches(argv, registry)
}

/// Whether one foreground `argv` provably runs `agentctl tail NAME
/// --follow` for `registry` (#2214), the read-only viewer shape.
fn argv_is_follow_tail_for(argv: &[String], agent_name: &str, registry: &Path) -> bool {
    argv_is_tail_for(argv, agent_name)
        && argv.iter().any(|token| token == "--follow")
        && argv_registry_matches(argv, registry)
}

/// Whether one foreground `argv` provably runs `agentctl tail NAME` (any
/// `--registry` etc. arguments may intervene): the executable names agentctl
/// and a `tail` argument is followed by the agent's name (#1973).
fn argv_is_tail_for(argv: &[String], agent_name: &str) -> bool {
    let Some(argv0) = argv.first() else {
        return false;
    };
    let executable = argv0.rsplit('/').next().unwrap_or(argv0);
    if !executable.starts_with("agentctl") {
        return false;
    }
    argv.windows(2)
        .any(|pair| pair[0] == "tail" && pair[1] == agent_name)
}

/// What a viewer proof found (#2214): see
/// [`ManagedAgents::headless_viewer_proof`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum HeadlessViewerProof {
    /// The pane provably runs this agent's console or follow tail.
    Live,
    /// Proven not a live viewer, with the reason.
    Dead(String),
    /// A recorded tail viewer with a non-idle pane (#2733): live, but
    /// not the paved console view. Distinct from `Dead` so automatic
    /// paths can exempt a protected coordinator's stale tail from
    /// close-and-replace while still healing a proven-dead viewer;
    /// a deliberate `repair` treats it as dead.
    StaleTail(String),
    /// Nothing could prove the state either way, with the reason.
    Unproven(String),
    /// The record names no viewer tab.
    NoViewer,
}

/// How a viewer recreation acted (#2214): see
/// [`ManagedAgents::recreate_headless_viewer`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ViewerRecreation {
    /// The viewer was already live; nothing was touched.
    AlreadyLive,
    /// The console was started in the recorded tab's own idle pane.
    InRecordedTab,
    /// The ensure path created (and recorded) a fresh console tab.
    EnsuredNew,
    /// The ensure path kept the recorded tab, and a reproof under the
    /// same viewer lock proved it live.
    EnsuredExisting,
    /// The ensure path kept the recorded tab, and a reproof under the
    /// same viewer lock still proved it dead, with the reason.
    StillDead(String),
    /// A proof under the viewer lock could not prove the state either
    /// way (#2791): nothing may call this failed or alert on it.
    Unproven(String),
    /// The final proof under the viewer lock found a protected
    /// coordinator's live stale tail (#2733), whatever an earlier
    /// proof saw: kept exactly as found, with the stale reason.
    StaleTailProtected(String),
}

/// What one pane of a recorded viewer tab provably runs (#2791). The
/// proof and the ensure path classify every pane this way, so listing
/// order cannot make one call a split live and the other duplicate it.
enum ViewerPaneState {
    /// This agent's console for this registry.
    Console,
    /// This agent's follow tail for this registry.
    Tail,
    /// A proven non-idle pane with a readable non-viewer foreground.
    Foreign,
    /// A proven idle shell.
    Idle,
    /// A proven non-idle pane with no readable foreground process.
    NonIdle,
    /// A pane whose foreground or idle-shell proof could not be read.
    Unproven(String),
}

/// Judge a recorded viewer tab from every pane in it (#2791), shared by
/// [`ManagedAgents::headless_viewer_proof`] and the ensure path. The
/// console itself is live whatever the record names; a recorded tail
/// with any tail, foreign, or other non-idle pane is a stale tail,
/// never live; otherwise a follow tail or a non-idle pane of a split
/// is live, then an unreadable pane is unproven, all-idle is unproven only
/// inside the creation grace, and a sole foreign pane is dead.
fn viewer_proof_from_states(
    agent_name: &str,
    tab: &str,
    states: &[ViewerPaneState],
    stale_tail: bool,
    young: bool,
) -> HeadlessViewerProof {
    let console = states
        .iter()
        .any(|state| matches!(state, ViewerPaneState::Console));
    let tail = states
        .iter()
        .any(|state| matches!(state, ViewerPaneState::Tail));
    let foreign = states
        .iter()
        .any(|state| matches!(state, ViewerPaneState::Foreign));
    let non_idle = states
        .iter()
        .any(|state| matches!(state, ViewerPaneState::NonIdle));
    let unproven = states.iter().find_map(|state| match state {
        ViewerPaneState::Unproven(reason) => Some(reason.clone()),
        _ => None,
    });
    if console {
        HeadlessViewerProof::Live
    } else if stale_tail && (tail || foreign || non_idle) {
        HeadlessViewerProof::StaleTail(format!(
            "viewer tab {tab} is a stale tail viewer (console is the paved view)"
        ))
    } else if tail || (states.len() > 1 && (foreign || non_idle)) {
        HeadlessViewerProof::Live
    } else if let Some(reason) = unproven {
        HeadlessViewerProof::Unproven(reason)
    } else if states
        .iter()
        .all(|state| matches!(state, ViewerPaneState::Idle))
    {
        if young {
            HeadlessViewerProof::Unproven(format!(
                "viewer tab {tab} was just created and is still starting"
            ))
        } else {
            HeadlessViewerProof::Dead(format!("viewer tab {tab} holds an idle shell"))
        }
    } else if foreign {
        HeadlessViewerProof::Dead(format!(
            "viewer tab {tab} does not run agentctl console {agent_name} or \
             agentctl tail {agent_name} --follow for this registry"
        ))
    } else {
        HeadlessViewerProof::Unproven(format!(
            "viewer tab {tab} has no readable foreground process"
        ))
    }
}

/// Whether a pane listing of a protected coordinator's recorded
/// tail tab is corroborated by Herdr's own tab report (#2733). A
/// listing can miss the live tail — persistently, in every proof —
/// while the tab's pane count does not: an empty listing proves the
/// tab dead only on Herdr's positive absence (`tab_not_found` or
/// its workspace gone) or a zero-pane report, and a nonempty one
/// only when the count equals the panes listed. Anything else —
/// a count that disagrees, a missing count, an unreadable report —
/// is unproven, so no automatic path creates, types or records a
/// console over a tail it merely failed to list.
///
/// # Errors
///
/// Why the listing is uncorroborated.
pub(crate) fn protected_tail_listing(
    tab: &str,
    listed: usize,
    report: &std::result::Result<crate::client::TabInfo, String>,
) -> std::result::Result<(), String> {
    match report {
        Err(error)
            if listed == 0
                && matches!(
                    missing_target(error),
                    Some("tab-missing" | "workspace-missing")
                ) =>
        {
            Ok(())
        }
        Ok(info) if listed == 0 && info.pane_count == Some(0) && info.agent_status.is_none() => {
            Ok(())
        }
        Ok(info)
            if listed > 0
                && u64::try_from(listed).is_ok_and(|listed| info.pane_count == Some(listed)) =>
        {
            Ok(())
        }
        Ok(info) => Err(format!(
            "viewer tab {tab} cannot be proved: the pane listing shows {listed} pane(s) \
             and Herdr's tab report counts {:?} with agent status {:?}",
            info.pane_count, info.agent_status
        )),
        Err(error) => Err(format!(
            "viewer tab {tab} cannot be proved: the pane listing shows {listed} pane(s) \
             and Herdr's tab report is unreadable: {error}"
        )),
    }
}

/// Which stage a console-tab ensure failed at (#1973, #2791): only a
/// failure to create the tab in a workspace at all may fall back to
/// another workspace, and only an inspection that proves nothing may
/// be reported unproven. Closing, creating, typing and saving are
/// actions, so their errors stay failures.
pub(crate) enum ViewerEnsureError {
    /// Any action failure; the caller reports it and may retry.
    Failed(AgentError),
    /// `create_tab_with_pane` itself failed in the attempted
    /// workspace. `closed` says that attempt already closed the
    /// recorded tab, so no later error of the ensure is pre-action.
    CreationFailed { error: AgentError, closed: bool },
    /// A record or pane listing read before any action could not be
    /// read, so the viewer state is unproven, never failed.
    InspectionUnproven(AgentError),
}

impl ViewerEnsureError {
    pub(crate) fn error(self) -> AgentError {
        match self {
            Self::Failed(error)
            | Self::CreationFailed { error, .. }
            | Self::InspectionUnproven(error) => error,
        }
    }
}

impl From<AgentError> for ViewerEnsureError {
    fn from(error: AgentError) -> Self {
        Self::Failed(error)
    }
}

impl From<crate::error::AdapterError> for ViewerEnsureError {
    fn from(error: crate::error::AdapterError) -> Self {
        Self::Failed(error.into())
    }
}

/// The record a process ancestry proves, if it proves one.
enum NearestPinned<'a> {
    None,
    One(&'a AgentRecord),
    /// More than one record pins the nearest harness ancestor.
    Ambiguous,
}

/// Of `records`, the one whose pinned acting process is the nearest
/// ancestor in `ancestry` (same boot, pid and start ticks). Two records
/// pinning that same nearest process — distinct generations included —
/// prove nobody: lookup order must never choose between a worker and an
/// agent with standing that happen to pin one harness. Local ancestry,
/// the relay's pipe holders and `--raw-slash` all take this one check
/// (#2838), so no path back to a proved caller is weaker than another.
fn nearest_pinned<'a>(records: &'a [AgentRecord], ancestry: &Ancestry) -> NearestPinned<'a> {
    let pins: Vec<(usize, &AgentRecord)> = records
        .iter()
        .filter_map(|record| {
            record
                .acting_process()
                .and_then(|identity| ancestry.position(identity))
                .map(|depth| (depth, record))
        })
        .collect();
    match pins.iter().map(|(depth, _)| *depth).min() {
        None => NearestPinned::None,
        Some(nearest) => {
            let mut at_nearest = pins
                .iter()
                .filter(|(depth, _)| *depth == nearest)
                .map(|(_, record)| *record);
            let record = at_nearest.next().expect("the minimum depth has a pin");
            if at_nearest.next().is_some() {
                NearestPinned::Ambiguous
            } else {
                NearestPinned::One(record)
            }
        }
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Every record of the registry this build can read, by name.
    fn readable_records(&self) -> Result<Vec<AgentRecord>> {
        readable_records_at(&self.registry)
    }

    /// The registry's canonical path, as edges record it.
    pub(super) fn registry_text(&self) -> String {
        fs::canonicalize(&self.registry)
            .unwrap_or_else(|_| self.registry.clone())
            .display()
            .to_string()
    }

    fn caller_ancestry(&self) -> Option<Ancestry> {
        #[cfg(test)]
        if let Some(ancestry) = &self.caller_ancestry {
            return ancestry.clone();
        }
        Ancestry::of_self().ok()
    }

    /// The registered agent this process acts for: the one whose pinned harness is the nearest
    /// ancestor of this process. `None` for a human at a shell, a timer, or a process whose
    /// ancestry stops at a box relay.
    pub(crate) fn caller_edge(&self) -> Option<Edge> {
        if let Some(proof) = crate::relay::current_proof() {
            return Some(Edge {
                unknown: Default::default(),
                agent: proof.sender,
                registry: self.registry_text(),
                token: proof.sender_token,
                proof: PROOF_ANCESTRY.to_owned(),
            });
        }
        let ancestry = self.caller_ancestry()?;
        self.edge_for_ancestry(&ancestry)
    }

    fn edge_for_ancestry(&self, ancestry: &Ancestry) -> Option<Edge> {
        let records = self.readable_records().ok()?;
        // Ambiguous proves nobody here too, not whichever record lookup
        // order reached first (#2838).
        let NearestPinned::One(record) = nearest_pinned(&records, ancestry) else {
            return None;
        };
        Some(Edge {
            unknown: Default::default(),
            agent: record.name.clone(),
            registry: self.registry_text(),
            token: record.token.clone(),
            proof: PROOF_ANCESTRY.to_owned(),
        })
    }

    /// Who this process is in this registry, for a chat lookup that must not act on a
    /// partial answer (#3049 chat-lookup-state-failures): a relay proof for a record
    /// of this registry, else the nearest pinned ancestor, else the agentcloud
    /// session's agent, over every record. Ancestry outranks the session word
    /// (#3060). A registry that cannot be inspected, a record that cannot be read,
    /// a consulted session two records answer to, or an ambiguous nearest pin is an
    /// error naming it, never nobody here; an absent registry and a process no
    /// record pins are nobody.
    pub(crate) fn caller_agent_checked(
        &self,
        cloud_session: Option<&str>,
    ) -> std::result::Result<Option<String>, String> {
        self.caller_agent_checked_with_proof(cloud_session, crate::relay::current_proof())
    }

    /// Chat bind and authorship proof (#3060): the checked caller
    /// with that same record's generation marker. The host relay
    /// installs its proof only around a relayed `send`, so no chat
    /// command consults it; ancestry outranks the cloud session
    /// word, and every record must read.
    pub(crate) fn caller_proof_checked(
        &self,
        cloud_session: Option<&str>,
    ) -> std::result::Result<Option<(String, Option<String>)>, String> {
        self.checked_caller(cloud_session, None)
    }

    /// [`Self::caller_agent_checked`] with the relay proof given, so a
    /// test can present one without a host relay send standing.
    pub(super) fn caller_agent_checked_with_proof(
        &self,
        cloud_session: Option<&str>,
        proof: Option<crate::relay::RelayProof>,
    ) -> std::result::Result<Option<String>, String> {
        Ok(self
            .checked_caller(cloud_session, proof)?
            .map(|(name, _)| name))
    }

    fn checked_caller(
        &self,
        cloud_session: Option<&str>,
        proof: Option<crate::relay::RelayProof>,
    ) -> std::result::Result<Option<(String, Option<String>)>, String> {
        let records = every_record_at(&self.registry).map_err(|error| error.to_string())?;
        // The marker comes from the record that proved the name,
        // never a reread a same-name replacement could answer.
        let proved = |record: &AgentRecord| {
            (
                record.name.clone(),
                (!record.token.is_empty()).then(|| token_marker(&record.token)),
            )
        };
        if let Some(proof) = proof {
            // The proof was captured against one registry's record, so
            // it names a caller only where that exact generation —
            // name, token, acting identity and slot, as the delivery
            // lock re-asserts it — still stands. In every other
            // registry the proved sender is nobody, never its name
            // lent to a same-named record and never the host process's
            // own ancestry.
            return Ok(records
                .iter()
                .find(|record| {
                    let sender = RelaySenderRecord::of(record);
                    sender.name == proof.sender
                        && sender.token == proof.sender_token
                        && sender.identity == Some(proof.sender_identity)
                        && sender.slot == proof.slot
                })
                .map(proved));
        }
        if let Some(ancestry) = self.caller_ancestry() {
            match nearest_pinned(&records, &ancestry) {
                NearestPinned::None => {}
                NearestPinned::One(record) => return Ok(Some(proved(record))),
                NearestPinned::Ambiguous => {
                    return Err(
                        "more than one registered agent pins the nearest harness ancestor, \
                         so the caller is ambiguous"
                            .to_owned(),
                    );
                }
            }
        }
        // The environment word is last: a spoofed or duplicate
        // session never outranks a pinned ancestor, and a consulted
        // duplicate is an error, never the first record.
        if let Some(session) = cloud_session.filter(|session| !session.is_empty()) {
            let mut matches = records.iter().filter(|record| {
                record.is_cloud() && record.session_value.as_deref() == Some(session)
            });
            if let Some(record) = matches.next() {
                if matches.next().is_some() {
                    return Err(
                        "more than one registered agent answers to this agentcloud session"
                            .to_owned(),
                    );
                }
                return Ok(Some(proved(record)));
            }
        }
        Ok(None)
    }

    /// The registered agent a relay proof-pipe holder acts for (#2935),
    /// by the same nearest-pin check a local caller takes. The holder is
    /// a process generation, not a bare pid: an ancestry whose first link
    /// is not the generation the pipe scan saw (the holder exited and its
    /// pid was reused between the two reads) proves nobody. An ambiguous
    /// holder is an error, never a skip, so another holder cannot speak
    /// past it (#2838). The record the ancestry matched is what returns,
    /// never its name alone: looking the name up again could hand the
    /// proof a same-name replacement's token and identity, a generation
    /// that was never the holder's ancestor.
    pub(crate) fn agent_for_holder(
        &self,
        pid: u32,
        start_ticks: u64,
    ) -> std::result::Result<Option<RelaySenderRecord>, String> {
        let Some(ancestry) = Ancestry::of(u64::from(pid)).ok() else {
            return Ok(None);
        };
        if ancestry
            .links
            .first()
            .is_none_or(|link| link.pid != u64::from(pid) || link.starttime_ticks != start_ticks)
        {
            return Ok(None);
        }
        self.agent_for_holder_ancestry(&ancestry)
    }

    /// [`Self::agent_for_holder`] over an ancestry already read.
    pub(crate) fn agent_for_holder_ancestry(
        &self,
        ancestry: &Ancestry,
    ) -> std::result::Result<Option<RelaySenderRecord>, String> {
        let Some(records) = self.readable_records().ok() else {
            return Ok(None);
        };
        match nearest_pinned(&records, ancestry) {
            NearestPinned::None => Ok(None),
            NearestPinned::One(record) => Ok(Some(RelaySenderRecord::of(record))),
            NearestPinned::Ambiguous => Err(
                "relay proof refused: more than one registered agent pins the nearest \
                 harness ancestor of a proof-pipe holder, so the sender is ambiguous; \
                 the send was not run"
                    .to_owned(),
            ),
        }
    }

    /// The relay-proof view of the record `name` names now: only the
    /// re-assertion under the delivery lock reads a record by name, to
    /// refuse when it is no longer the generation a proof captured.
    pub(crate) fn relay_sender_record(&self, name: &str) -> Option<RelaySenderRecord> {
        Some(RelaySenderRecord::of(&self.load(name).ok()?))
    }

    /// Whether the designation or any agent's edge names `token`, so a revive must keep it.
    pub(super) fn token_referenced(&self, token: &str) -> bool {
        let designated = read_designation(&self.registry)
            .ok()
            .flatten()
            .is_some_and(|designation| designation.token == token);
        designated
            || self.readable_records().is_ok_and(|records| {
                records.iter().any(|record| {
                    [CREATED_BY, MANAGED_BY]
                        .iter()
                        .filter_map(|key| record.edge(key))
                        .chain(record.parked().and_then(|p| p.previous_managed_by))
                        .any(|edge| edge.token == token)
                })
            })
    }

    /// Name an explicit manager for the next start on this manager
    /// (#2996, `start --managed-by`): the `manage --by` rules — a
    /// registered agent of this registry, never the new agent itself,
    /// recorded with proof `assigned`. A new record's fresh token can
    /// close no cycle. An unauthenticated environment name is never
    /// consulted, here or in [`Self::creation_edges`].
    pub fn set_start_managed_by(&self, agent: &str, manager: Option<&str>) -> Result<()> {
        let explicit = match manager {
            Some(manager) => {
                let record = self.load(manager)?;
                if record.name == agent {
                    return Err(fail(format!("agent {agent:?} cannot manage itself")));
                }
                Some(Edge {
                    unknown: Default::default(),
                    agent: record.name,
                    registry: self.registry_text(),
                    token: record.token,
                    proof: PROOF_ASSIGNED.to_owned(),
                })
            }
            None => None,
        };
        let mut start = self.start_edges.lock().expect("start edges lock poisoned");
        start.explicit = explicit;
        start.warning = None;
        Ok(())
    }

    /// Say why the next start records no edges. The CLI calls this
    /// with `Deliberate` for `--no-edges` and a profile's
    /// `record_edges: false`; internal registrations never do, so
    /// they stamp no unowned marker.
    pub fn set_start_edges_off(&self, why: super::coordination::EdgesOff) {
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .edges_off = why;
    }

    /// Who un-owned a lane, as far as this process can prove it.
    pub(super) fn unowned_proof(&self) -> Value {
        match self.caller_edge() {
            Some(edge) => json!({"kind": "agent", "agent": edge.agent, "token": edge.token}),
            None => json!({"kind": "unproved"}),
        }
    }

    /// The warning the last creation produced, taken once (#2996).
    pub fn take_start_edge_warning(&self) -> Option<String> {
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .warning
            .take()
    }

    /// The edges a new record gets from its creator, unless `record_edges` is off.
    /// `created_by` is ancestry alone; an explicit manager wins
    /// `managed_by`. A disagreement, or no provable edge, is kept as
    /// the start warning instead of silently losing a lieutenant.
    pub(super) fn creation_edges(&self, record: &mut AgentRecord, record_edges: bool) {
        let explicit = self
            .start_edges
            .lock()
            .expect("start edges lock poisoned")
            .explicit
            .clone();
        if !record_edges && explicit.is_none() {
            if self
                .start_edges
                .lock()
                .expect("start edges lock poisoned")
                .edges_off
                == super::coordination::EdgesOff::Deliberate
            {
                let proof = self.unowned_proof();
                record.set_unowned(Some(&super::coordination::unowned_marker(
                    unix_seconds(),
                    proof,
                    "no-edges",
                )));
            }
            return;
        }
        let ancestry = self.caller_edge();
        record.set_edge(CREATED_BY, ancestry.as_ref());
        record.set_edge(MANAGED_BY, explicit.as_ref().or(ancestry.as_ref()));
        self.start_edges
            .lock()
            .expect("start edges lock poisoned")
            .warning = start_edge_warning(&record.name, ancestry.as_ref(), explicit.as_ref());
    }

    /// Nodes for this registry at now, departure markers included.
    /// Callers that must fail closed check the markers first.
    pub(super) fn control_nodes(&self, records: &[AgentRecord]) -> Vec<ControlNode> {
        control_nodes_at(
            records,
            &super::coordination::read_departures(&self.registry),
            unix_seconds(),
        )
    }

    pub(super) fn clean_departures(&self) -> Result<Departures> {
        let departures = super::coordination::read_departures(&self.registry);
        departures.require_clean()?;
        Ok(departures)
    }

    /// Refuse a rewrite of `record` while a journal or a departure
    /// pins it, reading both fresh under whatever locks the caller
    /// already holds. A malformed departure marker and an unreadable
    /// journal both fail closed here, since neither can be told from
    /// a pin on this very record. Snapshot planners use
    /// [`RecordPin::of`] over the snapshot they judged instead.
    pub(super) fn refuse_pinned_record(&self, what: &str, record: &AgentRecord) -> Result<()> {
        match self.record_write_pin(&record.name, &record.token)? {
            Some(reason) => Err(refused(format!(
                "{what} refused: {reason}; nothing was changed"
            ))),
            None => Ok(()),
        }
    }

    /// Whether guidance may tell this process to park in its own
    /// voice. Parking belongs to the designated coordinator or the
    /// owner at a console, so the answer keys on who's calling,
    /// never on whose span the guidance is about. A proved
    /// registered caller that isn't the coordinator generation
    /// gets the command attributed to who can run it, and so does
    /// an ambiguous or stale caller, because guidance shouldn't
    /// hand out a command on a guess. No registered caller at all
    /// keeps the direct voice: that's the owner or an unregistered
    /// operator process, and nobody proved a lane is reading.
    pub(super) fn caller_may_park(&self, designated: Option<&str>) -> bool {
        let Ok(records) = self.readable_records() else {
            return false;
        };
        match self.registered_caller(&records) {
            Ok(None) => true,
            Ok(Some((name, token))) => {
                Some(name.as_str()) == designated
                    && self
                        .revalidate_registered_caller(&records, &name, &token)
                        .is_ok()
            }
            Err(_) => false,
        }
    }

    /// Whether guidance may tell this process to grant `target`
    /// in its own voice, the grant counterpart to
    /// [`Self::caller_may_park`]. The answer is wider than park's,
    /// so it isn't restated here: a proved, revalidated caller goes
    /// through `require_grant_standing` itself, over the same
    /// nodes and tree the guidance read, which means the lead
    /// above a nominal manager keeps the direct voice while a plain
    /// worker and a manager beside it don't. An ambiguous or stale
    /// caller gets the command attributed, because guidance
    /// shouldn't hand out authority on a guess. No registered
    /// caller at all keeps the direct voice, as park has it: that's
    /// the owner or an unregistered operator process, and nobody
    /// proved a lane is reading.
    pub(super) fn caller_may_grant(
        &self,
        view: super::coordination::TreeContext<'_>,
        tree: &EffectiveTree,
        target: &str,
    ) -> bool {
        let Ok(records) = self.readable_records() else {
            return false;
        };
        match self.registered_caller(&records) {
            Ok(None) => true,
            Ok(Some((name, token))) => {
                self.revalidate_registered_caller(&records, &name, &token)
                    .is_ok()
                    && self
                        .require_grant_standing(
                            "manager grant",
                            &super::coordination::CoordinationActor::Agent { name, token },
                            view,
                            tree,
                            target,
                        )
                        .is_ok()
            }
            Err(_) => false,
        }
    }

    /// `verb` — a grant phrase such as "grant the role with" — in
    /// the caller's own voice when this process may grant `target`,
    /// and attributed to who can when it may not. The command that
    /// follows stays in the text either way, since the reader may
    /// be the one carrying it to the coordinator. A capitalised
    /// verb keeps its sentence: "Grant the role" becomes "Have the
    /// coordinator … grant the role", not a lower-case opening.
    pub(super) fn grant_verb(
        &self,
        view: super::coordination::TreeContext<'_>,
        tree: &EffectiveTree,
        target: &str,
        verb: &str,
    ) -> String {
        if self.caller_may_grant(view, tree, target) {
            return verb.to_owned();
        }
        let mut chars = verb.chars();
        let first = chars.next().unwrap_or_default();
        let rest: String = chars.collect();
        let (have, verb) = if first.is_uppercase() {
            (
                "Have",
                format!("{}{rest}", first.to_lowercase().collect::<String>()),
            )
        } else {
            ("have", verb.to_owned())
        };
        format!("{have} the coordinator, the owner, or a granted manager above {target:?} {verb}")
    }

    /// The designation and the record it names now, found by token so a rename or revive keeps
    /// it.
    fn designated_record(
        &self,
        records: &[AgentRecord],
    ) -> Result<Option<(Designation, Option<AgentRecord>)>> {
        designated_record_from(&self.registry, records)
    }

    /// The name of the designated coordinator's current record, if one answers to it.
    pub(crate) fn designated_coordinator(&self) -> Result<Option<String>> {
        let records = self.readable_records()?;
        Ok(self
            .designated_record(&records)?
            .and_then(|(_, record)| record.map(|record| record.name)))
    }

    /// The proved calling agent's name, as `manage` proves its caller: the
    /// registered agent whose pinned harness is an ancestor of this process.
    /// Relationship sends (`send --to-manager`, `send --to-children`, #1904)
    /// require it, so an unproved caller is refused rather than guessed from
    /// `AGENTCTL_AGENT`.
    pub(crate) fn proved_caller(&self) -> Result<String> {
        self.caller_edge().map(|edge| edge.agent).ok_or_else(|| {
            fail(
                "cannot prove this process belongs to a registered agent (no pinned harness \
                 of this registry is among its ancestors); relationship sends need a proved \
                 caller, as `agentctl manage` does",
            )
        })
    }

    /// The registered agent this process acts for, as a `(name,
    /// token)` pair over `records`, or `None` when neither the host
    /// relay nor a pinned harness ancestor names one. Shared by
    /// every decision that admits the owner console only when no
    /// registered caller can be proved at all (#2838, #3135), so a
    /// lane cannot borrow the owner's terminal on one of them and
    /// not the other. The error is the bare reason; each caller
    /// wraps it in its own refusal and exit class.
    pub(super) fn registered_caller(
        &self,
        records: &[AgentRecord],
    ) -> std::result::Result<Option<(String, String)>, String> {
        if let Some(proof) = crate::relay::current_proof() {
            // The relay proved the sender from its pipe holder; the
            // snapshot match in `revalidate_registered_caller`
            // revalidates name and current token, and a delivery
            // lock re-asserts the proof itself where one is held.
            return Ok(Some((proof.sender, proof.sender_token)));
        }
        let Some(ancestry) = self.caller_ancestry() else {
            return Ok(None);
        };
        // The one nearest-pin check local and relay callers share;
        // two records pinning that process refuse rather than guess.
        match nearest_pinned(records, &ancestry) {
            NearestPinned::None => Ok(None),
            NearestPinned::One(record) => Ok(Some((record.name.clone(), record.token.clone()))),
            NearestPinned::Ambiguous => Err(
                "more than one registered agent pins the nearest harness ancestor of this \
                 process, so the caller is ambiguous"
                    .to_owned(),
            ),
        }
    }

    /// Revalidate a proved registered caller against one snapshot,
    /// shared by the relay and ancestry callers alike: the name must
    /// still be registered with exactly this current token (a former
    /// token, or a name reused by a new generation, refuses), no
    /// other record may answer to the token, current or former, its
    /// pinned process must be its alone, and it must be running or
    /// starting. The error is the bare reason, as
    /// [`Self::registered_caller`] leaves the wrapping to its caller.
    pub(super) fn revalidate_registered_caller<'r>(
        &self,
        records: &'r [AgentRecord],
        name: &str,
        token: &str,
    ) -> std::result::Result<&'r AgentRecord, String> {
        if records
            .iter()
            .filter(|record| record.answers_to(token))
            .count()
            > 1
        {
            return Err(format!(
                "more than one registered agent answers to the proved caller {name:?}'s \
                 current token, so the caller is ambiguous"
            ));
        }
        let Some(record) = records.iter().find(|record| record.name == name) else {
            return Err(format!(
                "the proved caller {name:?} is not in the registry snapshot this decision read"
            ));
        };
        if record.token != token {
            return Err(format!(
                "the proved caller {name:?}'s token is not its current token (a stale \
                 generation, or the name was reused)"
            ));
        }
        // The caller's pinned process must be this record's alone in
        // the snapshot. Local ancestry already refused a tie at the
        // nearest pin, but a relay proof was captured earlier: a
        // second record pinning that harness since — a distinct
        // generation included — makes the captured sender ambiguous
        // now.
        if let Some(identity) = record.acting_process() {
            if records.iter().any(|other| {
                other.name != name
                    && other.acting_process().is_some_and(|other| {
                        other.boot_id == identity.boot_id
                            && other.pid == identity.pid
                            && other.starttime_ticks == identity.starttime_ticks
                    })
            }) {
                return Err(format!(
                    "more than one registered agent pins the proved caller {name:?}'s harness \
                     process, so the caller is ambiguous"
                ));
            }
        }
        if !matches!(record.lifecycle.as_str(), "running" | "starting") {
            return Err(format!(
                "the proved caller {name:?} is {}, not running or starting",
                record.lifecycle
            ));
        }
        Ok(record)
    }

    /// Authorize `send --raw-slash` to `target` (#2838
    /// agentctl-model-failure-idle), fail closed, and return the
    /// provenance the queue document records. `owner_console` is the
    /// console's own owner-at-a-terminal proof, computed by the CLI and
    /// consulted only when no registered caller can be proved at all.
    ///
    /// A registered caller is proved first, by the host relay's proof or
    /// by the nearest pinned harness among this process's ancestors —
    /// never the environment, never the text — and a proved caller that
    /// is ambiguous, stale, stopped or without standing refuses here,
    /// with no fallthrough to the owner: a lane must not borrow the
    /// owner's terminal. Standing, in precedence order, is the
    /// designated coordinator, a manager of the target at any depth, or
    /// the coordinator tier (at least one live direct report — live is
    /// the record's lifecycle, `running` or `starting`, not a process
    /// liveness probe). Records and the designation come from one
    /// snapshot, and a record or designation that cannot be read refuses
    /// rather than reading as absent. This is an enqueue-time decision:
    /// a queued command is not reauthorized when a drain types it.
    ///
    /// Record tokens are generation ids, not secrets: this check proves
    /// which registered generation is calling, against a same-uid
    /// registry whose writers are already trusted.
    pub(crate) fn authorize_raw_slash(
        &self,
        target: &str,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<crate::sender_header::RawSlashProvenance> {
        let (target, records, designated) = self.raw_slash_snapshot(target)?;
        let caller = self
            .registered_caller(&records)
            .map_err(|reason| fail(format!("--raw-slash refused: {reason}; nothing was queued")))?;
        self.authorize_raw_slash_snapshot(
            &target,
            &records,
            designated.as_ref(),
            caller,
            owner_console,
        )
    }

    /// The provenance a send enqueues under, settled by a caller that
    /// already holds `target`'s delivery lock (#2838): the whole
    /// authorization — owner-console proof, registry snapshot, target
    /// eligibility and standing — runs after the lock wait, so a target
    /// replaced or stopped, or a standing revoked, while this send
    /// waited is judged as it stands now and never queued under a
    /// provenance proved before the wait. The target's own record cannot
    /// then move under the enqueue (its lifecycle takes this lock); the
    /// other records are a snapshot, not a registry-wide lock, so a
    /// standing changed in the moments between this decision and the
    /// enqueue is still the enqueue-time decision's residual.
    pub(super) fn raw_slash_provenance(
        &self,
        target: &str,
        raw: Option<RawSlash<'_>>,
    ) -> Result<Option<crate::sender_header::RawSlashProvenance>> {
        match raw {
            None => Ok(None),
            Some(RawSlash::Authorize(owner_console)) => {
                Ok(Some(self.authorize_raw_slash(target, owner_console())?))
            }
            #[cfg(test)]
            Some(RawSlash::Proven(provenance)) => Ok(Some(provenance.clone())),
        }
    }

    /// [`Self::authorize_raw_slash`] with the proved caller given as a
    /// `(name, token)` pair, so a test can present the stale or reused
    /// token a relay captured before the record moved on.
    #[cfg(test)]
    pub(crate) fn authorize_raw_slash_with_proved_caller(
        &self,
        target: &str,
        caller: Option<(String, String)>,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<crate::sender_header::RawSlashProvenance> {
        let (target, records, designated) = self.raw_slash_snapshot(target)?;
        self.authorize_raw_slash_snapshot(
            &target,
            &records,
            designated.as_ref(),
            caller,
            owner_console,
        )
    }

    /// The one snapshot a raw-slash decision reads: the target's
    /// canonical name (aliases resolved as every command resolves
    /// them), every registered record, and the record the designation
    /// names now. An unreadable record refuses — dropped, a malformed
    /// record pinning the caller's harness or answering to a resolved
    /// token would make an ambiguous registry read as a clean one — a
    /// designation read error propagates, and a target the snapshot no
    /// longer holds refuses.
    fn raw_slash_snapshot(
        &self,
        target: &str,
    ) -> Result<(String, Vec<AgentRecord>, Option<AgentRecord>)> {
        let target = self.load(target)?.name;
        let records = every_record_at(&self.registry).map_err(|error| {
            fail(format!(
                "--raw-slash refused: {error}, so the registry snapshot this decision \
                 needs is incomplete; nothing was queued"
            ))
        })?;
        let designation = designated_record_from(&self.registry, &records)?;
        // Every token this decision may resolve — a same-registry
        // `managed_by` edge (the target's chain and the caller's direct
        // reports are read through them) and the designation — must be
        // answered by at most one record, current or former (#2838).
        // `resolve` would otherwise pick whichever record lookup order
        // reached first. A duplicated token nothing names decides
        // nothing and does not refuse; the caller's own token is checked
        // the same way in the decision below.
        let registry = self.registry_text();
        let named = records
            .iter()
            .filter_map(|record| record.edge(MANAGED_BY))
            .filter(|edge| Path::new(&edge.registry) == Path::new(&registry))
            .map(|edge| edge.token)
            .chain(
                designation
                    .as_ref()
                    .map(|(designation, _)| designation.token.clone()),
            );
        for token in named {
            if records
                .iter()
                .filter(|record| record.answers_to(&token))
                .count()
                > 1
            {
                return Err(fail(
                    "--raw-slash refused: more than one registered agent answers to a \
                     token a managed_by edge or the designation names, so standing is \
                     ambiguous; nothing was queued",
                ));
            }
        }
        let designated = designation.and_then(|(_, record)| record);
        // Eligibility is part of the preflight, so a multi-target send
        // refuses an unprovable target before any copy is queued.
        if let Some(record) = records.iter().find(|record| record.name == target) {
            Self::raw_slash_record(record)?;
        }
        if !records.iter().any(|record| record.name == target) {
            return Err(fail(format!(
                "--raw-slash refused: agent {target:?} is not in the registry snapshot \
                 this decision read; nothing was queued"
            )));
        }
        Ok((target, records, designated))
    }

    /// The standing decision of [`Self::authorize_raw_slash`] over its
    /// snapshot. `caller` is the proved registered caller as a `(name,
    /// token)` pair, or `None` when no relay proof and no ancestry pin
    /// named one — only then may the owner console speak.
    fn authorize_raw_slash_snapshot(
        &self,
        target: &str,
        records: &[AgentRecord],
        designated: Option<&AgentRecord>,
        caller: Option<(String, String)>,
        owner_console: std::result::Result<(String, String), String>,
    ) -> Result<crate::sender_header::RawSlashProvenance> {
        let Some((name, token)) = caller else {
            return match owner_console {
                Ok((user, _tty)) => Ok(crate::sender_header::RawSlashProvenance {
                    sender: user,
                    proof: "owner-console".to_owned(),
                    sender_token: None,
                }),
                Err(reason) => Err(fail(format!(
                    "--raw-slash refused: it needs a proved coordinator (the designated \
                     coordinator, a manager of the target, or an agent with a live direct \
                     report, by process ancestry or the host relay) or the owner console, \
                     and this process is neither ({reason}); nothing was queued"
                ))),
            };
        };
        self.revalidate_registered_caller(records, &name, &token)
            .map_err(|reason| fail(format!("--raw-slash refused: {reason}; nothing was queued")))?;
        self.clean_departures()?;
        let nodes = self.control_nodes(records);
        let root = designated.map(|r| r.name.as_str());
        let registry = PathBuf::from(self.registry_text());
        // The designation resolves by token, former tokens included,
        // so a revived coordinator keeps it; the caller's current
        // token was validated above, and must be that record's.
        let proof = if designated
            .is_some_and(|designated| designated.name == name && designated.token == token)
        {
            "designated-coordinator"
        } else if name != target && manager_chain(&nodes, &registry, root, target).contains(&name) {
            "manager"
        } else if !proved_children(&nodes, &registry, root, &name, true).is_empty() {
            "coordinator-tier"
        } else {
            return Err(fail(format!(
                "--raw-slash refused: the proved caller {name:?} is not the designated \
                 coordinator, does not manage {target:?} at any depth, and has no live \
                 direct report; nothing was queued"
            )));
        };
        Ok(crate::sender_header::RawSlashProvenance {
            sender: name,
            proof: proof.to_owned(),
            sender_token: Some(token),
        })
    }

    /// Whom `send --to-manager` delivers to for the proved caller:
    /// [`controller_of`], because a lane whose manager stopped
    /// should reach somebody reachable. The second element says the
    /// answer isn't the proved direct parent, so the header records
    /// both an unreachable manager the walk skipped and a lane
    /// nobody proved reaching the coordinator only as the sink.
    pub(crate) fn manager_target(&self, caller: &str) -> Result<(String, bool)> {
        let (nodes, designated, registry) = self.control_view()?;
        let tree = effective_tree(&nodes, &registry, designated.as_deref());
        let direct = tree.proved_parent(caller).map(str::to_owned);
        match controller_of(&nodes, &registry, designated.as_deref(), caller) {
            Some(manager) => Ok((manager.clone(), direct.as_deref() != Some(manager.as_str()))),
            None => Err(fail(format!(
                "agent {caller:?} has no reachable manager and this registry designates no \
                 coordinator to take the message; name the recipient, or record a manager \
                 with `agentctl manage`"
            ))),
        }
    }

    /// Whom an orientation says `agent` answers to (owner 358):
    /// [`controller_of`] over the one role-effective tree, so the
    /// teaching names whoever `send --to-manager` and a watcher
    /// notice would actually reach. A nominal, parked, finished,
    /// departing, declined or revoked manager holds nothing here
    /// either, and its lane rolls up to the nearest manager who is
    /// real — the recorded chain alone would teach a fresh lane to
    /// message somebody the cap, the tree and tab order all agree
    /// doesn't hold it. Reachable stays `controller_of`'s sense,
    /// the record saying running or starting, because a paused
    /// manager is still the organizational truth while a
    /// launch-failed one can't be messaged at all.
    ///
    /// Two things differ from a notice, and both are the
    /// orientation's own. The agent may have no node for the tree
    /// to read, so this simulates one into the snapshot: a start
    /// gets the provisional lane its cap check judged, with an
    /// ancestry edge standing as its own creation proof, and a
    /// record in hand keeps its real node — creator, park, role
    /// and all — under the name it's being taught. That rename is
    /// what keeps a replace honest, since its record still carries
    /// the old name and a self-edge mustn't teach the new one that
    /// it answers to the old, while a coordinator about to be
    /// renamed stays the root and answers to nobody. And where a
    /// notice has to go somewhere, so `controller_of` ends at the
    /// designated sink however it stands, an orientation can
    /// honestly name no one: an unreachable sink answers nobody
    /// here rather than teaching a name nobody can message.
    /// Reads only, on the best-effort view a listing reads, and an
    /// unreadable registry answers nobody rather than refusing,
    /// because a help text must never fail.
    pub(super) fn orientation_manager(
        &self,
        agent: &str,
        edge: Option<&Edge>,
        own_token: Option<&str>,
    ) -> Option<String> {
        let records = self.readable_records().unwrap_or_default();
        let mut nodes = self.control_nodes(&records);
        let registry = PathBuf::from(self.registry_text());
        let is_self = |node: &ControlNode| {
            node.name == agent || own_token.is_some_and(|token| node.answers_to(token))
        };
        let designated = self
            .designated_record(&records)
            .ok()
            .flatten()
            .and_then(|(_, record)| record.map(|record| record.name));
        let designated_is_self = designated
            .as_deref()
            .is_some_and(|root| nodes.iter().any(|node| node.name == root && is_self(node)));
        // Only a token proves a standing node is this agent. A name
        // alone could be the lane a start is about to refuse, or a
        // replacement that took the name after the record in hand
        // went, and neither one's park or creator is this agent's.
        let own =
            own_token.and_then(|token| nodes.iter().find(|node| node.answers_to(token)).cloned());
        nodes.retain(|node| !is_self(node));
        let mut subject = match own {
            Some(node) => node,
            None => {
                // The cap check's provisional lane: live, with the
                // edge the record will carry. An ancestry edge is
                // its own `created_by` there, which is the whole
                // of creation authority, and an assigned one needs
                // no creator, since only the coordinator or a
                // current grant may hold it. A deliberate-unowned
                // start reads the same without its marker, because
                // the tree hangs either lane under the coordinator.
                let mut token = own_token
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("orientation-provisional-{}", std::process::id()));
                while nodes.iter().any(|node| node.answers_to(&token)) {
                    token.push('-');
                }
                ControlNode {
                    name: agent.to_owned(),
                    token,
                    former_tokens: Vec::new(),
                    managed_by: None,
                    managed_by_malformed: false,
                    created_by: edge.filter(|edge| edge.proof == PROOF_ANCESTRY).cloned(),
                    lifecycle: "running".to_owned(),
                    manager_role: None,
                    parked: None,
                    unowned: None,
                    finished: None,
                    departing: false,
                    standing: false,
                    now: unix_seconds(),
                    reachable: true,
                }
            }
        };
        subject.name = agent.to_owned();
        subject.managed_by = edge.cloned();
        if edge.is_some() {
            subject.managed_by_malformed = false;
        }
        nodes.push(subject);
        // Name order, as every tree caller keeps them, so the cycle
        // cut settles on the same lane it would anywhere else.
        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        let designated = if designated_is_self {
            Some(agent.to_owned())
        } else {
            designated
        };
        let manager = controller_of(&nodes, &registry, designated.as_deref(), agent)?;
        nodes
            .iter()
            .find(|node| node.name == manager && node.reachable)
            .map(|node| node.name.clone())
    }

    /// This registry's verdict words, with an unusable `done_markers`
    /// warned about on standard error: the one helper every
    /// orientation this manager renders reads through, so no caller
    /// can drop the warning.
    fn orientation_markers(&self) -> Vec<String> {
        let (markers, warning) = crate::orientation::markers(&self.registry);
        if let Some(warning) = warning {
            eprintln!("agentctl: {warning}");
        }
        markers
    }

    /// The orientation for `agent`, rendered with this registry's
    /// verdict words.
    pub(super) fn orientation_text(
        &self,
        agent: &str,
        edge: Option<&Edge>,
        own_token: Option<&str>,
        cloud: bool,
    ) -> String {
        let manager = self.orientation_manager(agent, edge, own_token);
        crate::orientation::render(
            Some(agent),
            manager.as_deref(),
            &self.orientation_markers(),
            cloud,
        )
    }

    /// [`Self::orientation_text`] for a record in hand, taught under
    /// `agent` — the new name, for a replace whose rename hasn't
    /// happened yet.
    pub(super) fn orientation_for_record(
        &self,
        record: &AgentRecord,
        agent: &str,
        cloud: bool,
    ) -> String {
        self.orientation_text(
            agent,
            record.edge(MANAGED_BY).as_ref(),
            Some(&record.token),
            cloud,
        )
    }

    /// The orientation `agentctl orientation` prints for whoever
    /// called: the checked caller (a relay proof only where that
    /// exact generation still stands in this registry, else the
    /// ancestry-proved agent), else `$AGENTCTL_AGENT` when a record
    /// answers to it (the headless wrapper sets it), else blanks. An
    /// error from the checked lookup — an unreadable record, an
    /// ambiguous pin — is blanks too, never a failure and never the
    /// environment's word over a registry that couldn't be read
    /// whole. Nothing here writes or migrates the registry.
    pub(crate) fn orientation_for_caller(&self, env_agent: Option<&str>) -> String {
        let blanks = || crate::orientation::render(None, None, &self.orientation_markers(), false);
        let proved = match self.caller_agent_checked(None) {
            Ok(proved) => proved,
            Err(_) => return blanks(),
        };
        let records = self.readable_records().unwrap_or_default();
        let caller = match proved {
            Some(name) => Some(name),
            None => env_agent
                .filter(|candidate| {
                    name(candidate).is_ok()
                        && records.iter().any(|record| record.name == *candidate)
                })
                .map(str::to_owned),
        };
        let Some(caller) = caller else {
            return blanks();
        };
        match records.iter().find(|record| record.name == caller) {
            Some(record) => self.orientation_for_record(record, &caller, record.is_cloud()),
            // The record vanished between the checked read and this
            // one; the name still stands, with no edge to read.
            None => self.orientation_text(&caller, None, None, false),
        }
    }

    /// The live direct reports somebody proved `caller` holds, for
    /// `send --to-children` (#1904), in name order. Fallback lanes
    /// take no broadcast, since the tree only hung them under the
    /// coordinator, and parked lanes take none either, since
    /// parking is an explicit decision that finished work may sit
    /// until its review.
    pub(crate) fn live_children(&self, caller: &str) -> Result<Vec<String>> {
        let (nodes, designated, registry) = self.control_view()?;
        Ok(
            proved_children(&nodes, &registry, designated.as_deref(), caller, true)
                .into_iter()
                .filter(|name| {
                    nodes
                        .iter()
                        .find(|node| &node.name == name)
                        .is_some_and(|node| node.parked.is_none())
                })
                .collect(),
        )
    }

    /// Whether `target` answers to `ancestor` through proved
    /// parents, at any depth (#2322): the coordinator-lean hook's
    /// test for "one of your lanes". A parked lane is still the
    /// coordinator's, while fallback placement proves nobody.
    /// Unreadable records answer no.
    pub(crate) fn manages(&self, ancestor: &str, target: &str) -> bool {
        let Ok((nodes, designated, registry)) = self.control_view() else {
            return false;
        };
        target != ancestor
            && manager_chain(&nodes, &registry, designated.as_deref(), target)
                .iter()
                .any(|manager| manager == ancestor)
    }

    /// The best-effort listing view: readable records, with an
    /// unreadable designation meaning a tree with no root rather
    /// than no tree, since granted and creation reports don't need
    /// one. The authoritative cap snapshot fails closed instead.
    fn listing_view(&self) -> Option<(Vec<ControlNode>, Option<String>, PathBuf)> {
        let records = self.readable_records().ok()?;
        let designated = self
            .designated_record(&records)
            .ok()
            .flatten()
            .and_then(|(_, r)| r.map(|r| r.name));
        Some((
            self.control_nodes(&records),
            designated,
            PathBuf::from(self.registry_text()),
        ))
    }

    /// How many direct children the tree hangs under `agent`, for
    /// the `children_count` of `list` and `status` rows (#1904).
    /// Placement in every lifecycle, fallback and parked lanes
    /// included, so it says where lanes nest and never what span
    /// they spend; the counted direct reports are that set.
    pub(crate) fn children_count(&self, agent: &str) -> usize {
        let Some((nodes, designated, registry)) = self.listing_view() else {
            return 0;
        };
        tree_children(&nodes, &registry, designated.as_deref(), agent, false).len()
    }

    /// The live direct reports the cap charges to `agent`, in name
    /// order, over the same best-effort view a listing reads. A cap
    /// decision itself never uses this: it judges its locked
    /// snapshot, malformed departures included.
    #[cfg(test)]
    pub(crate) fn counted_direct_reports(&self, agent: &str) -> Vec<String> {
        let Some((nodes, designated, registry)) = self.listing_view() else {
            return Vec::new();
        };
        let tree = effective_tree(&nodes, &registry, designated.as_deref());
        super::direct_reports::live_reports(&nodes, &tree, agent)
    }

    /// Every agent's direct-children count from ONE records pass, for a
    /// fleet listing (#2573 agentctl-list-fast): the per-agent
    /// [`Self::children_count`] re-read every record per agent, which made
    /// `list` quadratic in the registry size. An unreadable registry
    /// answers no counts, exactly as the per-agent call answers 0.
    pub(crate) fn children_counts(&self) -> BTreeMap<String, usize> {
        let Some((nodes, designated, registry)) = self.listing_view() else {
            return BTreeMap::new();
        };
        // One derivation for the fleet, not one per agent.
        let tree = effective_tree(&nodes, &registry, designated.as_deref());
        nodes
            .iter()
            .map(|node| {
                (
                    node.name.clone(),
                    nodes
                        .iter()
                        .filter(|n| {
                            n.name != node.name && tree.parent(&n.name) == Some(node.name.as_str())
                        })
                        .count(),
                )
            })
            .collect()
    }

    /// The skip-level header value for a send from registered agent `sender`
    /// to `target` (#1904), computed from the current records; `None` when
    /// the send is direct, peer or unrelated, or either name is unknown.
    pub(crate) fn skip_level_for(&self, sender: &str, target: &str) -> Option<String> {
        let (nodes, designated, registry) = self.control_view().ok()?;
        skip_level_value(&nodes, &registry, designated.as_deref(), sender, target)
    }

    /// The ordering facts of this registry (#2950
    /// agentctl-tab-ordering-policy), with the designated coordinator
    /// resolved from the designation by token: the live `managed_by`
    /// tree's resolved parents, liaison seats from bridge targets and
    /// explicit marks, and workers pinned to a live chat thread.
    /// Bridges are the ones serving this registry
    /// ([`crate::chat_lookup::candidates_for_registry`]), so tab sync
    /// and list agree and a bridge serving another registry cannot
    /// mark or pin a same-named local agent.
    /// Best-effort: an unreadable registry yields empty facts (every
    /// agent ranks as a worker by name) rather than failing a listing.
    pub(crate) fn ordering_facts(&self) -> crate::tab_order::OrderFacts {
        let Ok(records) = self.readable_records() else {
            return crate::tab_order::OrderFacts {
                unchecked_bridges: crate::tab_order::journal_unchecked_for_registry(&self.registry),
                ..Default::default()
            };
        };
        let designated = self
            .designated_record(&records)
            .ok()
            .flatten()
            .and_then(|(_, record)| record.map(|record| record.name));
        self.ordering_facts_from(&records, designated)
    }

    /// [`Self::ordering_facts`] with `designated` given (restore's
    /// config coordinator, which wins over the designation there).
    pub(crate) fn ordering_facts_with_designated(
        &self,
        designated: Option<&str>,
    ) -> crate::tab_order::OrderFacts {
        let Ok(records) = self.readable_records() else {
            return crate::tab_order::OrderFacts {
                designated: designated.map(str::to_owned),
                unchecked_bridges: crate::tab_order::journal_unchecked_for_registry(&self.registry),
                ..Default::default()
            };
        };
        self.ordering_facts_from(&records, designated.map(str::to_owned))
    }

    /// [`Self::ordering_facts`] over records already read.
    fn ordering_facts_from(
        &self,
        records: &[AgentRecord],
        designated: Option<String>,
    ) -> crate::tab_order::OrderFacts {
        let nodes = self.control_nodes(records);
        self.ordering_facts_at(records, designated, &nodes)
    }

    /// [`Self::ordering_facts_from`] over nodes a snapshot already
    /// built, so an org document orders by the departures and time
    /// its plan judged rather than a fresh read.
    fn ordering_facts_at(
        &self,
        records: &[AgentRecord],
        designated: Option<String>,
        nodes: &[ControlNode],
    ) -> crate::tab_order::OrderFacts {
        let registry = PathBuf::from(self.registry_text());
        let parents = effective_tree(nodes, &registry, designated.as_deref())
            .parents
            .into_iter()
            .filter_map(|(n, p)| p.map(|p| (n, p)))
            .collect();
        let roles = crate::tab_order::profile_roles(&self.registry);
        let liaison_marked = records
            .iter()
            .filter(|record| {
                crate::tab_order::liaison_marked(
                    record.profile.as_deref(),
                    record
                        .profile
                        .as_deref()
                        .and_then(|profile| roles.get(profile))
                        .map(String::as_str),
                    record.record_role().as_deref(),
                )
            })
            .map(|record| record.name.clone())
            .collect();
        // Discovery whole, not candidates alone: a journal ranks
        // nobody and still stands unchecked in the facts (#3085).
        let discovery = crate::chat_lookup::discovery_for_registry(&self.registry);
        let unchecked_bridges = crate::tab_order::unchecked_journal_bridges(&discovery.evidence);
        let candidates = discovery.candidates;
        let bridge_targets = candidates
            .iter()
            .map(|candidate| candidate.agent.clone())
            .collect();
        let states: Vec<PathBuf> = candidates
            .into_iter()
            .map(|candidate| candidate.state)
            .collect();
        let agents: Vec<(String, String, Vec<String>)> = records
            .iter()
            .map(|record| {
                (
                    record.name.clone(),
                    record.token.clone(),
                    record.former_tokens(),
                )
            })
            .collect();
        crate::tab_order::OrderFacts {
            designated,
            bridge_targets,
            liaison_marked,
            parents,
            thread_pinned: crate::tab_order::thread_pinned_agents(&states, &agents),
            unchecked_bridges,
        }
    }

    /// What control decisions read: every readable record as a node, the designated
    /// coordinator's current name, and the registry path edges must name to count.
    pub(crate) fn control_view(&self) -> Result<(Vec<ControlNode>, Option<String>, PathBuf)> {
        self.clean_departures()?;
        let records = self.readable_records()?;
        let designated = self
            .designated_record(&records)?
            .and_then(|(_, record)| record.map(|record| record.name));
        Ok((
            self.control_nodes(&records),
            designated,
            PathBuf::from(self.registry_text()),
        ))
    }

    pub(super) fn designation_lock(&self) -> Result<File> {
        agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        let path = self.registry.join(DESIGNATION_LOCK);
        let file = agent::open_private_lock(&path, "coordinator designation lock")?;
        file.lock_exclusive()
            .map_err(|error| fail(error.to_string()))?;
        Ok(file)
    }

    /// Check every agent-teams declaration under `teams_state` after a coordinator handover
    /// (#721), and fix what the handover made stale:
    ///
    /// - a deliverer naming this registry and pinned to the old coordinator's name loses the
    ///   pin, so delivery resolves this registry's designated coordinator at send time; a pin to
    ///   any other name (not the new coordinator) is flagged for a human;
    /// - a pinned coordinator process (`coordinator.designation: "pinned"`), which decides who
    ///   may send for the team: in a declaration naming this registry it becomes
    ///   `{"designation": "registry"}` when it is the old coordinator's harness, a process that
    ///   is gone, or unreadable (a pin to some other live process is flagged); in a declaration
    ///   naming no registry (what `agent-teams init --coordinator-self` writes) a pin to exactly
    ///   the old coordinator's harness is moved to the new coordinator's harness. Without this
    ///   the new coordinator's sends are refused as sender-not-coordinator.
    ///
    /// Returns the JSON report embedded in `coordinator set`'s output.
    fn team_declarations_handover(
        &self,
        teams_state: &Path,
        old: Option<&str>,
        old_identity: Option<CustomProcessIdentity>,
        new_record: &AgentRecord,
    ) -> Value {
        let registry = self.registry_text();
        // The record comes from the caller, never a reread by name:
        // org move holds every lifecycle lock and has already judged
        // this exact generation, and a `load` here could prune an
        // expired alias beside a live record instead (#3135).
        let new = new_record.name.as_str();
        let new_identity = new_record.acting_process().cloned();
        let mut fixed = Vec::new();
        let mut flagged = Vec::new();
        let mut checked = 0_usize;
        for (path, mut document) in declarations_all(teams_state) {
            let naming = declaration_names_registry(&document, &self.registry);
            let team = document
                .get("team")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned();
            let pin = pinned_designation(&document);
            if !naming {
                // Only a pin to exactly the old harness is this registry's business.
                let Some(Some(identity)) = pin else { continue };
                if old_identity.as_ref() != Some(&identity) {
                    continue;
                }
                checked += 1;
                let Some(successor) = &new_identity else {
                    flagged.push(json!({
                        "team": team, "pinned_designation": true,
                        "reason": "declaration pins the old coordinator's harness and the new coordinator has no pinned harness process to move it to",
                        "fix": format!("re-run `agent-teams init {team} --coordinator-self` from the new coordinator, or `agent-teams init {team} --registry {registry}`"),
                    }));
                    continue;
                };
                document["coordinator"]["harness_identity"] = json!(successor);
                document["updated_at"] = json!(now_seconds());
                document["updated_by"] = json!("agentctl coordinator set (handover)");
                match agent::atomic_json(&path, &document) {
                    Ok(()) => fixed.push(json!({
                        "team": team, "repinned_designation": true,
                        "declaration": path.to_string_lossy(),
                    })),
                    Err(error) => flagged.push(json!({
                        "team": team, "pinned_designation": true,
                        "reason": format!("could not rewrite the declaration: {error}"),
                        "fix": format!("re-run `agent-teams init {team} --coordinator-self` from the new coordinator"),
                    })),
                }
                continue;
            }
            checked += 1;
            let mut unpinned_designation = false;
            if let Some(identity) = pin {
                let stale = match &identity {
                    None => true,
                    Some(identity) => {
                        old_identity.as_ref() == Some(identity)
                            || self.client.process_liveness(identity) == ProcessLiveness::Dead
                    }
                };
                if stale {
                    document["coordinator"] = registry_designation();
                    unpinned_designation = true;
                } else {
                    flagged.push(json!({
                        "team": team, "pinned_designation": true,
                        "reason": "declaration pins a live coordinator process that is not the old coordinator's harness",
                        "fix": format!("re-run `agent-teams init {team} --registry {registry}` so sender standing follows the designated coordinator"),
                    }));
                }
            }
            let pinned = document
                .get("deliverer")
                .and_then(|deliverer| deliverer.get("agent"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut was_pinned = None;
            match &pinned {
                Some(agent) if Some(agent.as_str()) == old && agent != new => {
                    if let Some(deliverer) =
                        document.get_mut("deliverer").and_then(Value::as_object_mut)
                    {
                        deliverer.remove("agent");
                    }
                    was_pinned = Some(agent.clone());
                }
                Some(agent) if agent != new => flagged.push(json!({
                    "team": team, "pinned": agent,
                    "reason": "declaration pins an agent that is neither the old nor the new coordinator",
                    "fix": format!("re-run `agent-teams init {team} --registry {registry}` to drop the pin"),
                })),
                _ => {}
            }
            if !unpinned_designation && was_pinned.is_none() {
                continue;
            }
            document["updated_at"] = json!(now_seconds());
            document["updated_by"] = json!("agentctl coordinator set (handover)");
            match agent::atomic_json(&path, &document) {
                Ok(()) => fixed.push(json!({
                    "team": team, "was_pinned": was_pinned,
                    "unpinned_designation": unpinned_designation,
                    "declaration": path.to_string_lossy(),
                })),
                Err(error) => flagged.push(json!({
                    "team": team, "pinned": was_pinned,
                    "reason": format!("could not rewrite the declaration: {error}"),
                    "fix": format!("re-run `agent-teams init {team} --registry {registry}`"),
                })),
            }
        }
        json!({"checked": checked, "fixed": fixed, "flagged": flagged})
    }

    /// The acting process of the generation `designation` (the one being replaced) names, which
    /// `old` (its current name) identifies: its live record when that record still is the designated
    /// generation (its token or a former one), else its archived record (`archive/*/agent.json`
    /// with the designated token), so a coordinator stopped before the handover is still known,
    /// and a different agent registered since under the same name is never taken for it.
    fn designated_generation_process(
        &self,
        old: &str,
        designation: &Designation,
    ) -> Option<CustomProcessIdentity> {
        if let Ok(record) = self.load(old) {
            if record.token == designation.token
                || record.former_tokens().contains(&designation.token)
            {
                return record.acting_process().cloned();
            }
        }
        let entries = fs::read_dir(self.registry.join("archive")).ok()?;
        for entry in entries.flatten() {
            let Some(document) = fs::read(entry.path().join("agent.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            else {
                continue;
            };
            if document.get("token").and_then(Value::as_str) != Some(designation.token.as_str()) {
                continue;
            }
            return ["harness_identity", "custom_process_identity"]
                .iter()
                .filter_map(|key| document.get(*key).cloned())
                .filter_map(|value| serde_json::from_value::<CustomProcessIdentity>(value).ok())
                .find(CustomProcessIdentity::valid);
        }
        None
    }

    /// Designate the registered agent `agent_name` as this registry's coordinator,
    /// rewiring the previous generation's reports to it first (#3129).
    /// This is the one seam every replacement reaches — a plain set, a
    /// handover and `stop --handover-to`, health turnover's same-name
    /// replacement, and `--as-coordinator` alike — so none of them can
    /// zero a counted span while every lane keeps reporting here.
    pub fn coordinator_set(&self, agent_name: &str) -> Result<Value> {
        self.coordinator_set_in(agent_name, &agent_teams_state_dir())
    }

    /// [`Self::coordinator_set`], fixing the agent-teams declarations under `teams_state`.
    pub(crate) fn coordinator_set_in(&self, agent_name: &str, teams_state: &Path) -> Result<Value> {
        self.coordinator_set_in_judging(agent_name, teams_state, None)
    }

    /// [`Self::coordinator_set_in`] for a handover, which has already
    /// judged the target's custody itself (#3437 review): a dead
    /// target's revive outcome names the set, and a live one's
    /// standing reading does. The judged proof rides in so the set
    /// can hold the designation to exactly that state, and so a
    /// target a journal still pins meets the journal fence below
    /// with its set named rather than the bare "revive is
    /// incomplete" refusal. Judging a journal earns no exemption
    /// from that fence: designation may clear a finished stamp and
    /// the rewire may clear a manager edge, and either rewrite
    /// breaks the digest completion checks, so a live target beside
    /// a revive, rename, or restart journal refuses whole whoever
    /// read its custody first.
    fn coordinator_set_allowing_pending_revive(
        &self,
        agent_name: &str,
        judged: &super::revive::CustodyStandingProof,
    ) -> Result<Value> {
        self.coordinator_set_in_judging(agent_name, &agent_teams_state_dir(), Some(judged))
    }

    fn coordinator_set_in_judging(
        &self,
        agent_name: &str,
        teams_state: &Path,
        judged: Option<&super::revive::CustodyStandingProof>,
    ) -> Result<Value> {
        // Binding before designation, the one global order (#3135
        // review): binding, designation, sorted lifecycle locks, cap
        // leaf. The binding lock stands through the rewire and the
        // designation write, then drops before the declarations work.
        let chat_binding = chat_binding_lock(&self.registry)?;
        let _lock = self.designation_lock()?;
        // The designated name even when its record is gone (stopped first, or retired dead),
        // so a deliverer pinned to it is still recognised as the old coordinator's.
        let previous = read_designation(&self.registry).ok().flatten();
        let old = self.designated_coordinator().ok().flatten().or_else(|| {
            previous
                .as_ref()
                .map(|designation| designation.name.clone())
        });
        let old_identity = old
            .as_deref()
            .zip(previous.as_ref())
            .and_then(|(name, designation)| self.designated_generation_process(name, designation));
        let record = self.load_allowing_pending_revive(agent_name)?;
        // Exactness, not compatibility (#3437 review): the handover
        // judged one record beside one journal pair and the custody
        // files that pair reached, and a journal, a carry or a
        // switch journal that arrived afterwards, or a winner who
        // replaced the record, isn't the lane its custody reading
        // named. Three tokens alone let the carry and the switch
        // journal ride through unnamed, since neither moves a
        // token. Holding the target lock throughout was never
        // available — the revive takes it itself, and carrying it
        // here would invert the documented lock order — so the
        // state is proved again here, in the rewire's locked plan,
        // and once more under the target's lock before the write.
        // A plain set read no custody, so it proves only the record
        // and journal it judged.
        let prove =
            |this: &Self, expected: &super::revive::StandingCustodySnapshot| -> Result<()> {
                let moved = &this.custody_snapshot(&record.name)? != expected
                    || match judged {
                        Some(proof) => &this.custody_standing_proof(&record.name)? != proof,
                        None => false,
                    };
                if moved {
                    return Err(fail(format!(
                        "coordinator target {:?} changed after it was judged, so nothing was \
                     designated and no report moved; repeat the command",
                        record.name
                    )));
                }
                Ok(())
            };
        if let Some(judged) = judged {
            prove(self, &judged.snapshot)?;
        }
        if judged.is_none() {
            // A plain set still refuses the journal, but with the
            // set it holds beside the reason (#3437 review): the
            // ordinary load's refusal named no prompt at all, and
            // `stop --handover-to` reaches the designation through
            // here. The record's own name answers for an alias.
            if let Some(error) = self.pending_journal_refusal(
                &record.name,
                |token| {
                    format!(
                        "revive of '{}' is incomplete; rerun `agentctl revive {} --expected-token {token}` to finish it before designating it",
                        record.name, record.name
                    )
                },
            )? {
                return Err(error);
            }
        }
        // Never designate a target that never started (#747): a half-failed handover
        // would strand inter-team delivery on a launch_failed record. A running record
        // whose harness died stays designatable: the designation follows its revive.
        // The check stands before the rewire, so a refused target moves no report.
        if matches!(
            record.lifecycle.as_str(),
            "launch_failed" | "stopped" | "stopping"
        ) {
            return Err(fail(format!(
                "coordinator target {agent_name:?} is not alive (lifecycle {}); start or revive it first",
                record.lifecycle
            )));
        }
        self.clean_departures()?;
        if record.parked().is_some() {
            return Err(refused(format!(
                "coordinator set refused: {agent_name:?} is parked; {} it first with '{}'",
                self.park_verb(old.as_deref(), "unpark"),
                self.unpark_command(&record.name)
            )));
        }
        if super::coordination::read_departures(&self.registry).names_current_token(&record.token) {
            return Err(refused(format!(
                "coordinator set refused: {agent_name:?} is departing; designation wins over a stamp, not over a departure")));
        }
        // The target refuses whole when a journal pins it, before
        // any report moves. Designation may clear its finished
        // stamp and the rewire may clear its own manager edge, and
        // either rewrite breaks the digest completion checks.
        // Skipping those writes instead would designate a
        // generation completion is about to replace. Every kind
        // counts, a revive journal a handover already judged and a
        // former-token switch journal included, and a malformed
        // journal fails closed through the same reader; custody
        // only names what the refusal leaves standing, and a
        // handover replaces that naming with its composed set.
        let pinned = self
            .pending_journal_names()
            .map_err(|error| self.with_standing_custody(&record.name, error))?;
        if pinned.contains(&record.name) {
            return Err(self.with_standing_custody(
                &record.name,
                RecordPin::Journal.refusal("coordinator set", &record.name),
            ));
        }
        // A first designation and a same-generation set have no
        // rewire to borrow locks from, so they lock the target and
        // the cap leaf themselves.
        let own_locks = if previous
            .as_ref()
            .is_none_or(|p| record.answers_to(&p.token))
        {
            Some((self.lock_exact(&record.name)?, self.direct_reports_lock()?))
        } else {
            None
        };
        if own_locks.is_some() {
            // A departure or a journal can land during the lock
            // wait, and no rewire stands here to recheck the target
            // under its lock. This is that recheck.
            let locked = self
                .load(&record.name)
                .map_err(|error| self.with_standing_custody(&record.name, error))?;
            self.refuse_pinned_record("coordinator set", &locked)
                .map_err(|error| self.with_standing_custody(&record.name, error))?;
        }
        // #3129: the old generation's reports move before the
        // designation does, and the rewire locks stand through the
        // designation write. A write failure therefore leaves the
        // old coordinator designated and the same command able to
        // finish, while no start can record a lane under the old
        // coordinator in between. The rewire belongs here, in a set,
        // and must never move into `designate_locked` or the write
        // it shares: an org move (#3135) reaches that half holding
        // every lifecycle lock and the cap leaf, where a rewire
        // would wait on its own flocks, and it has just pinned every
        // report where the plan put it, so rewiring the old
        // coordinator's reports to the new root there would defeat
        // the command even if it could take the locks.
        // One expectation for both doors (#3437 review): a plain set
        // judged this record beside no journal, and a journal landing
        // during its lock wait is the same moved lane a handover
        // refuses. The proof rides in the rewire's plan, which runs
        // again in the locked snapshot before the first edge writes,
        // because proving it after the rewire moved every report and
        // then claimed nothing was designated.
        let expected = judged.map(|judged| judged.snapshot.clone()).unwrap_or(
            super::revive::StandingCustodySnapshot {
                record: Some(record.token.clone()),
                journal: None,
                operation: Default::default(),
            },
        );
        let rewire =
            self.rewire_coordinator_reports(previous.as_ref(), &record, || prove(self, &expected))?;
        let rewired = rewire
            .as_ref()
            .map_or_else(Vec::new, |rewire| rewire.rewired.clone());
        let coordinator_edge_cleared = rewire
            .as_ref()
            .is_some_and(|rewire| rewire.coordinator_edge_cleared);
        let skipped = rewire
            .as_ref()
            .map_or_else(Vec::new, |rewire| rewire.skipped.clone());
        let pin_warnings = rewire
            .as_ref()
            .map_or_else(Vec::new, |rewire| rewire.warnings.clone());
        // Designation wins over a stamp: a finished or dead lane
        // may be designated, as one whose harness died already may,
        // and the stamp clears under the locks that stand. The
        // guarded save is its own last fence, since a pin an older
        // build left during the rewire still refuses the rewrite.
        let name = record.name.clone();
        let mut record = self
            .load(&name)
            .map_err(|error| self.with_standing_custody(&name, error))?;
        let arrived_finished = record.finished();
        if arrived_finished.is_some() {
            record.set_finished(None);
            self.save(&record)
                .map_err(|error| self.with_standing_custody(&name, error))?;
        }
        // The judged state once more, under whichever lock stands
        // (#3437 review). The rewire holds the target's lifecycle
        // lock when it runs, and a first or same-generation set
        // already holds that lock itself above, so taking it here
        // in either shape would wait on this call's own flock. The
        // proof runs after the stamp clears rather than before it,
        // because the stamp is a record write the custody files
        // don't name — the token and every carry stay exactly as
        // judged — while a carry or journal that arrived during
        // the rewire still stops the designation write.
        prove(self, &expected)?;
        self.write_designation_locked(&record)?;
        drop(rewire);
        drop(own_locks);
        drop(chat_binding);
        let mut report =
            self.designation_report_locked(&record, old.as_deref(), old_identity, teams_state)?;
        report["direct_reports"] = json!({
            "previous": old,
            "rewired": rewired,
            "skipped": skipped,
            "coordinator_edge_cleared": coordinator_edge_cleared,
        });
        // The new root's span, over the cap included, and a tree
        // materially wider than it (#3129): a replacement is exactly
        // when a coordinator needs to hear both. An org move carries
        // its own warnings for every manager its plan touches, so
        // this stays with the set rather than the shared half.
        let mut warnings = pin_warnings;
        warnings.extend(self.designated_direct_report_warnings(&record.name));
        if let Some(stamp) = &arrived_finished {
            warnings.insert(0, format!(
                "direct reports: the new coordinator {:?} arrived finished ({} stamp), and designation cleared the stamp without bringing any old reports back",
                record.name, stamp.kind));
            report["arrived_finished"] = json!(stamp.kind);
        }
        if !warnings.is_empty() {
            report["direct_report_warnings"] = json!(warnings);
        }
        Ok(report)
    }

    /// The designation write and its side effects, with the
    /// designation lock already held and `record` already judged:
    /// `coordinator.json`, then the team-declaration fixes, then the
    /// host index. `org move` (#3135) reaches this under its whole
    /// lock set, where calling [`Self::coordinator_set_in`] would
    /// wait on its own designation flock, and `record` is the exact
    /// generation its snapshot read rather than a reread by name.
    /// Report rewiring doesn't belong in here: a coordinator
    /// replacement (#3129) rewires in `coordinator_set_in` first,
    /// while an org move has just pinned every report where it must
    /// stay, and rewiring them to the new root in this shared half
    /// would defeat the command.
    pub(super) fn designate_locked(
        &self,
        record: &AgentRecord,
        old: Option<&str>,
        old_identity: Option<CustomProcessIdentity>,
        teams_state: &Path,
    ) -> Result<Value> {
        self.write_designation_locked(record)?;
        self.designation_report_locked(record, old, old_identity, teams_state)
    }

    /// `coordinator.json` alone, with the designation lock held.
    /// The set splits this from the report below so its rewire and
    /// chat-binding locks can drop as soon as the designation
    /// lands, before any declarations work; an org move keeps its
    /// whole lock set through both, because its read-back follows.
    pub(super) fn write_designation_locked(&self, record: &AgentRecord) -> Result<()> {
        // Never designate a target that never started (#747), as the
        // set checks before its rewire and the org planner refuses
        // by name; this stays as the shared write's own guard.
        if record.lifecycle == "launch_failed" {
            return Err(fail(format!(
                "coordinator target {:?} is not alive (lifecycle {}); start or revive it first",
                record.name, record.lifecycle
            )));
        }
        let designation = Designation {
            unknown: Default::default(),
            schema: DESIGNATION_SCHEMA.to_owned(),
            name: record.name.clone(),
            token: record.token.clone(),
            set_at: now_seconds(),
            set_by: self.caller_edge(),
        };
        agent::atomic_json(
            &self.registry.join(DESIGNATION_FILE),
            &serde_json::to_value(&designation).map_err(|error| fail(error.to_string()))?,
        )?;
        Ok(())
    }

    /// What a landed designation reports, with the designation lock
    /// still held: `coordinator show`, the team-declaration fixes,
    /// then the host index. No lock is taken inside.
    fn designation_report_locked(
        &self,
        record: &AgentRecord,
        old: Option<&str>,
        old_identity: Option<CustomProcessIdentity>,
        teams_state: &Path,
    ) -> Result<Value> {
        let mut report = self.coordinator_show()?;
        report["team_declarations"] =
            self.team_declarations_handover(teams_state, old, old_identity, record);
        report["host_index"] = match self.host_index_refresh() {
            Ok(path) => json!({"registered": true, "path": path.to_string_lossy()}),
            Err(error) => json!({"registered": false, "error": error.to_string()}),
        };
        Ok(report)
    }

    /// Move `agent_name`'s Herdr tab to its canonical index in its
    /// workspace when it is a coordinator or liaison (#2950
    /// agentctl-tab-ordering-policy): lead class (the designated
    /// coordinator or a liaison seat) or coordinator class (at least
    /// one direct report). A coordinator profile or role mark alone no
    /// longer moves a tab. Best-effort: with no Herdr socket nothing
    /// happens, and a failed move is reported on standard error and
    /// never fails the command that asked for it. `socket` is the Herdr
    /// socket to use ([`crate::tab_order::socket_for`]); `None` does
    /// nothing.
    pub fn bring_coordinator_tab_forward(&self, agent_name: &str, socket: Option<&Path>) {
        let Some(socket) = socket else {
            return;
        };
        if let Err(error) = self.bring_coordinator_tab_forward_through(agent_name, socket) {
            eprintln!(
                "agentctl: could not move coordinator {agent_name}'s tab to the front of its \
                 workspace: {error}"
            );
        }
    }

    /// [`Self::bring_coordinator_tab_forward`] for every registered agent (`revive --all`).
    pub fn bring_every_coordinator_tab_forward(&self, socket: Option<&Path>) {
        if socket.is_none() {
            return;
        }
        for name in self.registered_names().unwrap_or_default() {
            self.bring_coordinator_tab_forward(&name, socket);
        }
    }

    /// [`Self::bring_coordinator_tab_forward`] through the Herdr socket at `socket`: the index the
    /// tab moved to, or `None` when it is no coordinator or liaison, has no tab, or was already
    /// in place.
    pub(crate) fn bring_coordinator_tab_forward_through(
        &self,
        agent_name: &str,
        socket: &Path,
    ) -> std::result::Result<Option<usize>, String> {
        let records = self.readable_records().map_err(|error| error.to_string())?;
        let Some(record) = records.iter().find(|record| record.name == agent_name) else {
            return Ok(None);
        };
        if record.is_cloud() {
            return Ok(None);
        }
        let designated = self
            .designated_record(&records)
            .ok()
            .flatten()
            .and_then(|(_, record)| record.map(|record| record.name));
        let facts = self.ordering_facts_from(&records, designated);
        let counts = facts.counts();
        let class = facts.class_for(agent_name, &counts);
        if class != crate::tab_order::CLASS_LEAD && class != crate::tab_order::CLASS_COORDINATOR {
            return Ok(None);
        }
        // A headless coordinator has no pane or tab of its own: its viewer
        // tab is the tab to bring forward (#1225 Phase 1). Its workspace is
        // the viewer tab's own, when the record names none.
        let viewer = record.viewer_tab();
        let tab = record.tab_id.as_deref().or(viewer.as_deref());
        let workspace = record.workspace_id.as_deref().or_else(|| {
            viewer
                .as_deref()
                .and_then(|tab| tab.split(':').next())
                .filter(|workspace| !workspace.is_empty())
        });
        let (Some(workspace), Some(tab)) = (workspace, tab) else {
            return Ok(None);
        };
        // The ordering key of every tab this registry's records claim
        // in the workspace (seat and viewer tabs alike rank as their
        // agent); tabs no verified claim covers rank unmanaged in
        // `bring_forward`. Only verified claims count, as in hygiene
        // (`crate::tabs::claim_verified`): a seat claim is verified
        // when the record's workspace is this workspace and its pane,
        // when it names one by workspace prefix, is this workspace's;
        // a viewer claim when the record's workspace is this workspace
        // or unrecorded with the viewer tab naming this workspace. A
        // verified seat claim outranks a viewer claim on the same tab,
        // and among verified claims of one kind the strongest key
        // counts, so a stale claimant cannot downgrade a tab's key.
        let mut seat_keys: BTreeMap<String, crate::tab_order::OrderKey> = BTreeMap::new();
        let mut viewer_keys: BTreeMap<String, crate::tab_order::OrderKey> = BTreeMap::new();
        let keep_strongest = |keys: &mut BTreeMap<String, crate::tab_order::OrderKey>,
                              tab: &str,
                              key: crate::tab_order::OrderKey| {
            match keys.get(tab) {
                Some(held) if *held <= key => {}
                _ => {
                    keys.insert(tab.to_owned(), key);
                }
            }
        };
        for other in &records {
            let key = facts.key_for(&other.name, &counts);
            let seat_verified = other.workspace_id.as_deref() == Some(workspace)
                && other.pane_id.as_deref().is_some_and(|pane| {
                    pane.split(':').next() == Some(workspace) || !pane.contains(':')
                });
            if seat_verified {
                if let Some(seat) = &other.tab_id {
                    keep_strongest(&mut seat_keys, seat, key.clone());
                }
            }
            if let Some(viewer) = other.viewer_tab() {
                let viewer_verified = other.workspace_id.as_deref() == Some(workspace)
                    || (other.workspace_id.is_none()
                        && viewer.split(':').next() == Some(workspace));
                if viewer_verified {
                    keep_strongest(&mut viewer_keys, &viewer, key);
                }
            }
        }
        let mut keys = viewer_keys;
        keys.extend(seat_keys);
        crate::tab_order::bring_forward(socket, workspace, tab, &keys)
    }

    /// Whether the old lane of a handover can stop, judged before
    /// anything moves (#3328 review), with the options its stop takes.
    ///
    /// Designating first left a taken-over, turning-over or
    /// unjudgeable old coordinator running with its designation gone,
    /// which is the one state a handover exists to avoid. The judging
    /// is [`Self::stop_preflight`]'s, and the lifecycle lock it takes
    /// drops before the designation, whose report rewire takes that
    /// lock itself.
    fn handover_stop_preflight(&self, old_name: &str) -> Result<StopOptions> {
        let record = self.load(old_name)?;
        // A slotted old coordinator keeps its slot (#3328): a plain
        // stop would refuse on the lane's own live harness. The slot
        // awaits a coordinator decision, as it does for any keep-slot
        // teardown.
        let mut options = StopOptions {
            keep_slot: record.slot.as_deref().is_some_and(|slot| !slot.is_empty()),
            ..StopOptions::default()
        };
        options.expected_token = Some(self.stop_preflight(old_name, &options)?);
        Ok(options)
    }

    /// Every deterministic refusal a stop with `options` can make,
    /// judged in the stop's own order and through its own guards,
    /// answering the generation it judged. `stop --handover-to` asks
    /// this before it designates, on the dead-record paths too.
    ///
    /// It used to ask about `--keep-slot` alone, and only off those
    /// paths (#3328 review), so a wrong `--expected-token` moved the
    /// designation and then refused — exactly the state the preflight
    /// exists to prevent, and deterministic rather than racy. Each
    /// runtime now answers through the guards its retirement runs:
    /// the headless slot plan, caller check, blocked wrapper and live
    /// orphan; the turn runner's dead runtime under its own lock; the
    /// cloud record's pane, endpoint and tool, resolved read-only so
    /// nothing contacts agentcloud or persists a thing; and a dead
    /// record's exact token, bytes and digest beside its death proof.
    /// A pane gets the refusals its stop makes before any side effect,
    /// the slot plan and a free archive included.
    ///
    /// Abandoning a provably dead revive candidate stays with the
    /// stop too (#3437 review): this judges that the candidate is
    /// dead and reads the record beside its journal, but it moves
    /// nothing, since a guard below or a handover that fails first
    /// would otherwise leave the journal moved away for a
    /// retirement that never happened.
    ///
    /// What stays with the stop is what races it either way, or can't
    /// be answered without doing it. A live pane's census, ownership
    /// and identity proofs, its queued UI input and output snapshot,
    /// and the implicit managed-dead route that census selects aren't
    /// mirrored here; neither are the identity lock and the session
    /// capture under it, the wrapper ask and its lock wait, the clean
    /// slot's second judgement, the cloud halt and session archive, or
    /// the rechecks each retirement makes at publication. Filling the
    /// answered generation into a caller's options narrows what's
    /// left to those races, since a replacement can't be the lane the
    /// stop then retires.
    ///
    /// The lifecycle lock stands for the judging and drops before the
    /// designation, whose report rewire takes that lock itself.
    /// Nothing here makes the pair atomic: the lock order
    /// `direct_reports.rs` documents is why the designation can't
    /// stand inside this lock at all.
    pub(crate) fn stop_preflight(&self, old_name: &str, options: &StopOptions) -> Result<String> {
        self.stop_preflight_inner(old_name, options, None, true)
    }

    /// The stop wrapper's preflight, with the recovery sink threaded
    /// to every guard that can name a recovery. Its lock drops before
    /// departure preparation takes its narrow rounds.
    pub(crate) fn stop_preflight_prepare(
        &self,
        old_name: &str,
        options: &StopOptions,
        recovery: &mut RecoveryAction,
    ) -> Result<String> {
        // A real stop retries a blocked wrapper, so the prepare
        // variant doesn't borrow the handover-only refusal. The
        // guards, the archive and the dead orphan still judge here.
        self.stop_preflight_inner(old_name, options, Some(recovery), false)
    }

    fn stop_preflight_inner(
        &self,
        old_name: &str,
        options: &StopOptions,
        recovery: Option<&mut RecoveryAction>,
        refuse_blocked_wrapper: bool,
    ) -> Result<String> {
        let _lock = self.lock(old_name)?;
        let old_name = self.canonicalise(old_name)?;
        let old_name = old_name.as_str();
        // Whether the caller will render the recovery itself. The
        // guards below want a sink either way, but a fabricated one
        // nobody reads mustn't count as the caller's: the journal
        // loads answer a bare "is incomplete" when a sink stands,
        // because the stop CLI prints the rerun from it, so a
        // handover preflight that invented a sink and dropped it
        // lost the remedy altogether (#3437 review).
        let caller_sink = recovery.is_some();
        let mut local = RecoveryAction::Doctor;
        let recovery: &mut RecoveryAction = match recovery {
            Some(recovery) => recovery,
            None => &mut local,
        };
        // A dead candidate is judged, never abandoned, here
        // (#3437 review): every guard below can still refuse, and
        // a handover can still fail before its stop, so the journal
        // stands until the stop itself moves it. The record loads
        // on the terms that judgement proved — the active record
        // names the journal's old token in the directory the journal
        // pinned — while a live or unproven candidate keeps the
        // ordinary load's incomplete refusal. Both loads carry the
        // caller's recovery sink when there is one, so a rename
        // journal beside a dead candidate fills the same typed
        // advice the ordinary stop load fills; without one, each
        // refusal names its rerun, as the ordinary load does.
        let dead_revive = self.dead_revive_for_stop(old_name, options)?.is_some();
        let record = if dead_revive {
            self.load_allowing_pending_revive_with_stop_advice(
                old_name,
                caller_sink.then_some(&mut *recovery),
            )?
        } else {
            self.load_with_stop_advice(old_name, caller_sink.then_some(&mut *recovery))?
        };
        // The load fenced a live revive or rename journal, and the
        // dead candidate above is the one journal this stop owns. A
        // restart journal is the pin left: stopping here would
        // archive the lane out from under an interrupted restart,
        // switch, or replace without saying anything superseded
        // it, so the stop refuses with that rerun and the standing
        // custody named, as bare revive and plain restart fence
        // behind a switch. Custody doesn't soften that answer for
        // a same-harness `exited` journal or a former-token switch
        // journal, since either one's completion still checks the
        // bytes a stop would archive away. A departure marker is
        // deliberately not checked, since a repeat stop has to
        // converge its own marker. This runs in the preflight, so
        // no departure is prepared and nobody's span moves.
        self.refuse_stop_journal_pin(&record.name, dead_revive)?;
        Self::stop_option_guards(&record, options)?;
        if record.adapter == turn_runner::ADAPTER {
            self.turn_runner_stop_guards(&record, options, recovery)?;
            return Ok(record.token);
        }
        if record.is_headless() {
            self.headless_stop_preflight(&record, options, refuse_blocked_wrapper)?;
            return Ok(record.token);
        }
        if options.retire_dead_adoption {
            Self::dead_adoption_anchor(&record)?;
        }
        if options.retire_dead_native {
            Self::dead_native_anchor(&record)?;
        }
        if !record.is_cloud() {
            record.supported()?;
            if options.skip_cloud_halt {
                return Err(fail("--skip-cloud-halt applies only to agentcloud agents"));
            }
        }
        Self::check_stop_token(old_name, &record, options)?;
        if record.is_cloud() {
            self.cloud_stop_preflight(&record, options)?;
            return Ok(record.token);
        }
        if self.pending_move_destination_for_stop(&record)?.is_some() {
            *recovery = RecoveryAction::Move {
                name: record.name.clone(),
                token: record.token.clone(),
            };
            return Err(fail(format!(
                "refusing to stop {old_name:?}: move is incomplete"
            )));
        }
        self.slot_stop_plan(old_name, &record, options.keep_slot)?;
        if self.dead_record_stop_preflight(old_name, &record, options, recovery, dead_revive)? {
            return Ok(record.token);
        }
        if options.expected_record_sha256.is_some() {
            return Err(fail(
                "--expected-record-sha256 requires --recover-legacy-adoption or --retire-dead-adoption",
            ));
        }
        self.check_archive_destination(&record)?;
        Ok(record.token)
    }

    /// Atomic coordinator handover (#747): judge whether the old lane can stop, verify
    /// the new coordinator is alive (reviving its record first when it is dead), designate
    /// it, and only then stop the old one. Any failure before designation leaves the old
    /// coordinator running and designated.
    pub fn handover(&self, old_name: &str, new_name: &str) -> Result<Value> {
        if old_name == new_name {
            return Err(fail("handover needs two different agent names"));
        }
        // Not `load` (#3437 review): a pending pane journal beside
        // the target is this handover's to judge, through the revive
        // below when the target is dead and through the standing
        // reading when it's alive, and either way its custody set
        // and damage have to reach the answer. The ordinary load
        // refused the journal by name alone, so neither shape ever
        // reached that code.
        let record = self.load_allowing_pending_revive(new_name)?;
        // The record's own name from here, so an alias reaches the
        // revive, the standing reading and the designation under the
        // name their journals and directories actually use.
        let new_name = record.name.clone();
        let new_name = new_name.as_str();
        // The old lane under its current name too, and the same-lane
        // check again on those names (#3437 review). The raw check
        // above is the cheap first answer, but a kept old name slips
        // past it in either order: this load canonicalised the
        // target, and the lock and load below would have resolved
        // the old alias themselves, so the old lane could be
        // designated as its own successor and then stopped. The
        // stop guard already compares canonical names for exactly
        // this reason. Resolving here rather than for the comparison
        // alone keeps the alias note `canonical_name` doesn't print,
        // and the rest of the operation uses the name its journals
        // and directories actually use, since abandoning a dead
        // candidate matches a journal by name and pinning the agent
        // directory consults no alias at all. An unknown old lane
        // comes back unchanged, so its missing-lane error still
        // comes from the preflight.
        let old_name = match self.resolve_alias(old_name)? {
            Some((current, alias)) => {
                self.note_alias(old_name, &alias);
                current
            }
            None => old_name.to_owned(),
        };
        let old_name = old_name.as_str();
        if old_name == new_name {
            return Err(fail("handover needs two different agent names"));
        }
        // A journal list that won't list refuses here, with the
        // target's carry and switch set named beside the list's
        // damage (#3437 review). Pre-existing damage used to die in
        // the preflight instead, whose ordinary load propagates the
        // list error before it ever looks for a name, so the refusal
        // named no set at all on either path. A readable journal
        // passes, since it's the revive's or the standing reading's
        // to judge below. Nothing earlier stands to union it with, so
        // its own sentence is the whole answer here.
        self.refuse_unlistable_journal_list(new_name)
            .map_err(|refusal| refusal.error)?;
        // The old lane's stop is judged first (#3328 review), before a
        // revive or a designation can move anything. Its journal
        // fence reads the whole registry's journals strictly, so a
        // torn journal standing for the target stops the handover
        // here, before any standing reading exists to compose — and
        // that fence names the old lane's custody beside its error,
        // which says nothing about the lane this handover is about.
        // The target's standing set, bound to the record already in
        // hand, replaces it, as the composed set does for the stop
        // after the designation.
        let stop_options = self.handover_stop_preflight(old_name).map_err(|error| {
            let (ids, damage) =
                self.standing_unrestored_custody_bound(new_name, Some(&record.token));
            super::revive::name_custody_in_error(error, &ids, &damage)
        })?;
        super::revive::checkpoint("handover-after-stop-preflight")?;
        // A headless lane has no anchor, so the identity reading below
        // called every dead wrapper alive and never reached the revive
        // that now works (#3328). Its wrapper is the liveness: a blocked
        // one still isn't back, and revive reports the remedy. The
        // wrapper is judged from the record in hand rather than through
        // `check_headless_wrapper` (#3437 review), whose own load
        // answers nothing beside a pending journal and would have sent
        // a dead headless target down the alive path on its missing
        // anchor alone.
        let alive = record.lifecycle != "launch_failed"
            && if record.is_headless() {
                self.directory(new_name).is_ok_and(|directory| {
                    matches!(
                        Self::judged_wrapper_state(&record, &directory),
                        super::headless::WrapperState::Alive(_)
                    )
                })
            } else {
                record
                    .harness_anchor()
                    .or(record.custom_process_identity.as_ref())
                    .is_none_or(|identity| {
                        self.client.process_liveness(identity) != ProcessLiveness::Dead
                    })
            };
        let revived = if alive {
            // A live target can still owe the tree a revive debt, and
            // designating it beside one leaves its edge unrejudged.
            // The settlement fences its own journals — a debt beside
            // any journal reports standing rather than amending
            // a pinned record — and it runs before the custody proof
            // below, so that proof captures the lane the settlement
            // left rather than the one it found. A debt that stays
            // standing refuses with the standing custody named,
            // because the journal holding it there is usually the
            // one holding prompts too.
            let settled = self
                .settle_revive_debts_for(new_name)
                .map_err(|error| self.with_standing_custody(new_name, error))?;
            if let Some(settled) = settled {
                if settled["revive_debt_standing"] == true {
                    return Err(self.with_standing_custody(
                        new_name,
                        fail(format!(
                            "a revive debt for {new_name:?} still stands ({}), so the \
                             handover designated nobody",
                            settled["debt_outcomes"]
                        )),
                    ));
                }
            }
            None
        } else {
            // The plain revive settles a standing debt and launches
            // nothing, which would hand the team to a lane that never
            // came up, so the debts settle first and the lane still
            // launches. This isn't the final report either: the
            // designation and the stop still stand between this
            // revive and the caller, so the carry stays under the
            // published token until this result is ready below
            // (#3437 review). The outcome carries the set and its
            // token out with it, since a handover's set is exactly
            // the revive's, and a debt that stays standing answers
            // in that same outcome rather than beside it.
            let outcome = self.revive_settling_debts_deferring_custody(
                new_name,
                std::time::Duration::from_secs(30),
            );
            if let Err(error) = &outcome.result {
                return Err(error.clone());
            }
            Some(outcome)
        };
        // This revive may be the one that finishes a pending journal
        // (#3437), so its result can't shrink to the boolean below:
        // the prompts a later decision had settled would reach
        // nobody, exactly as they wouldn't through a team or restore
        // row that kept only counts. The whole outcome composes
        // here, not just its ids (#3437 review), because an
        // abandonment whose recursion relaunched a headless wrapper
        // can come back with damage from its re-read of the old
        // copy and no ids at all — the dead candidate held the only
        // ones, and they're retracted — and keeping the bare set
        // reported that lane as a clean queue. The composed helpers
        // the other rows use name the damage warning beside the ids
        // and alone, and a replacement still names nothing. A
        // designation or a stop that then fails names the same set
        // and warning in its own error, through the one closure, and
        // the carry stands for the next operation besides.
        // A target that was already alive met no revive at all, so
        // nobody else read its carry (#3437 review): a lone carry
        // beside a live pane used to hand over as a clean queue,
        // and a pane or switch journal beside one now refuses the
        // designation whole, so this reading is what names its set
        // in that refusal. The snapshot holds both halves, since
        // the journal blocking this name may name neither token the
        // live record holds, and nothing is spent either way — a
        // handover that revived nothing collected no sidecar.
        // What this handover judged, exact (#3437 review). An alive
        // target's proof comes before its standing reading, so the
        // reading and the final check answer for the same custody
        // files; a revived one published its generation with no
        // journal standing, and a standing reading joins its outcome
        // under the proof taken here, because a carry settled between
        // the revive and that proof would otherwise be captured as
        // judged without ever being named. Anything else at the end
        // is a lane that moved.
        let (custody, judged, expected) = match &revived {
            None => {
                let judged = match self.custody_standing_proof(new_name) {
                    Ok(judged) => judged,
                    Err(_) => {
                        return Err(self
                            .refuse_unlistable_journal_list(new_name)
                            .map_err(|refusal| refusal.error)
                            .err()
                            .unwrap_or_else(|| fail("the revive journal list changed")));
                    }
                };
                if judged.snapshot.record.as_deref() != Some(record.token.as_str()) {
                    return Err(fail(format!(
                        "handover target {new_name:?} was replaced after it was judged, so \
                         nothing was designated; rerun the handover"
                    )));
                }
                let (ids, damage) =
                    self.standing_unrestored_custody_snapshot(new_name, &judged.snapshot);
                let expected = judged.snapshot.clone();
                (
                    super::revive::ComposedCustody::prior(&ids, &damage, &[]),
                    judged,
                    expected,
                )
            }
            Some(outcome) => {
                let custody = super::revive::ComposedCustody::earlier(&[])
                    .then_retirement(&outcome.retired)
                    .then(
                        &outcome.unrestored,
                        outcome.judgement,
                        &outcome.damage,
                        &outcome.retracted,
                    );
                let expected = super::revive::StandingCustodySnapshot {
                    record: Some(
                        outcome
                            .result
                            .as_ref()
                            .ok()
                            .and_then(|result| result["token"].as_str().map(str::to_owned))
                            .unwrap_or_else(|| record.token.clone()),
                    ),
                    journal: None,
                    operation: Default::default(),
                };
                let judged = self
                    .custody_standing_proof(new_name)
                    .map_err(|error| super::revive::name_composed_in_error(error, &custody))?;
                // Only beside the published generation: a winner's
                // standing set isn't this handover's to name, and the
                // final check refuses that record bare.
                let custody = if judged.snapshot.record == expected.record {
                    let (ids, damage) =
                        self.standing_unrestored_custody_snapshot(new_name, &judged.snapshot);
                    custody.then(
                        &ids,
                        super::revive::CustodyJudgement::NotJudged,
                        &damage,
                        &[],
                    )
                } else {
                    custody
                };
                (custody, judged, expected)
            }
        };
        let named = |error: AgentError| super::revive::name_composed_in_error(error, &custody);
        // The list again, just before anything moves (#3437 review).
        // The standing reading above swallows a list that broke
        // after the preflight into damage, and only this check
        // unions the fresh damage into the composed set, so without
        // it the designation's own fence would refuse with a partial
        // set — or, where the list broke after that fence, the
        // designation could land and the old lane's stop then fail
        // on that same list, leaving the old coordinator running
        // with its designation gone — the state the preflight exists
        // to prevent. A dead
        // target's revive refuses a list it can't read, but the list
        // can still break after that revive, so both shapes ask here.
        // Neither reading is the whole set on its own (#3437 review).
        // `named` alone would strip what the fresh reading captured
        // and replace it with a set that can predate the breakage,
        // while the fresh refusal alone reaches only the record's
        // carry and switch journal: a list that broke after an alive
        // target's standing reading lost the candidate copy's ids
        // and its damage, and one that broke after a dead target's
        // revive could drop that outcome's damage. Composing the
        // fresh set onto `custody` unions ids and damage, filters
        // every retraction in force, and keeps a replacement's
        // `None`, so the merged set is what the error names.
        super::revive::checkpoint("handover-before-final-journal-list").map_err(named)?;
        if let Err(refusal) = self.refuse_unlistable_journal_list(new_name) {
            let merged = custody
                .then(
                    &refusal.captured.unrestored,
                    refusal.captured.judgement,
                    &refusal.captured.damage,
                    &refusal.captured.retracted,
                )
                .then_retirement(&refusal.captured.retired);
            return Err(super::revive::name_composed_in_error(
                refusal.error,
                &merged,
            ));
        }
        // A readable journal that arrived after the custody reading
        // mustn't ride through unnamed, since the check above refuses
        // only an unlistable list and the designation's fence would
        // otherwise quote the stale set (#3437 review). Comparing
        // three tokens still let
        // a carry or a switch journal do the same, since neither
        // moves one, so the whole proof answers here and the
        // designation proves it again under the target's lock. A
        // changed record is a replacement and names nothing; anything
        // else beside the same record refuses with the fresh set
        // unioned in, so the refusal quotes the lane as it stands,
        // a switch journal holding no prompts included.
        let current = self.custody_standing_proof(new_name).map_err(named)?;
        if current != judged || judged.snapshot != expected {
            if current.snapshot.record != expected.record {
                // A replacement clears the judged lane's ids, since
                // they aren't the winner's to quote, but a retirement
                // the revive made still happened and the refusal
                // names it.
                let replaced =
                    custody.then(&[], super::revive::CustodyJudgement::Replaced, &[], &[]);
                return Err(super::revive::name_composed_in_error(
                    fail(format!(
                        "handover target {new_name:?} was replaced after it was judged, so \
                         nothing was designated; rerun the handover"
                    )),
                    &replaced,
                ));
            }
            let (ids, damage) = self.standing_unrestored_custody_checked(new_name);
            let merged = custody.then(
                &ids,
                super::revive::CustodyJudgement::NotJudged,
                &damage,
                &[],
            );
            return Err(super::revive::name_composed_in_error(
                fail(if current.snapshot.journal != expected.journal {
                    format!(
                        "a revive journal for handover target {new_name:?} changed after it was \
                         judged, so nothing was designated; rerun the handover"
                    )
                } else {
                    format!(
                        "the custody standing for handover target {new_name:?} changed after \
                         it was judged, so nothing was designated; rerun the handover"
                    )
                }),
                &merged,
            ));
        }
        let designation = self
            .coordinator_set_allowing_pending_revive(new_name, &judged)
            .map_err(named)?;
        let stopped = self
            .stop_with_options(old_name, stop_options)
            .map_err(named)?;
        let mut result = json!({
            "old": old_name,
            "new": new_name,
            "revived_new": revived.is_some(),
            "designation": designation,
            "stopped": stopped,
        });
        super::revive::name_custody_in_result(&mut result, &custody);
        // One lock attempt only, inside the consumer: the designation
        // has already moved, so a busy lane keeps its carry for the
        // next operation rather than parking the handover behind it.
        // The sidecar is trimmed to the composed row first (#3437
        // review), since a reused candidate id the composition
        // retracted mustn't be spent by a result that refuses to
        // name it.
        if let Some(reported) = super::revive::trim_reported_orphan_custody(
            revived.and_then(|outcome| outcome.reported),
            &custody,
        ) {
            self.consume_orphan_custody_reports(std::slice::from_ref(&reported));
        }
        Ok(result)
    }

    /// Whether `agent_name`'s recorded harness process is positively gone (kernel evidence of a
    /// changed generation or exit); a record without a pinned process, or a probe that cannot
    /// tell, is not dead.
    pub fn harness_dead(&self, agent_name: &str) -> bool {
        self.load(agent_name)
            .ok()
            .and_then(|record| record.acting_process().cloned())
            .is_some_and(|identity| {
                self.client.process_liveness(&identity) == ProcessLiveness::Dead
            })
    }

    /// Report the designation and the state of the agent it names.
    pub fn coordinator_show(&self) -> Result<Value> {
        let records = self.readable_records()?;
        let Some((designation, current)) = self.designated_record(&records)? else {
            return Ok(json!({"designated": false, "registry": self.registry_text()}));
        };
        let boot = agent_queue::identity::current_boot_id().ok();
        let state = match &current {
            Some(record) => json!(record.lifecycle),
            None if self.archived_token(&designation.token) => json!("coordinator-stopped"),
            None if records.iter().any(|record| record.name == designation.name) => {
                json!("replaced")
            }
            None => json!("missing"),
        };
        Ok(json!({
            "designated": true,
            "registry": self.registry_text(),
            "name": current.as_ref().map_or(designation.name.clone(), |record| record.name.clone()),
            "designated_name": designation.name,
            "token": current.as_ref().map_or(designation.token.clone(), |record| record.token.clone()),
            "designated_token": designation.token,
            "set_at": designation.set_at,
            "set_by": designation.set_by,
            "state": state,
            "harness_pid": current.as_ref().and_then(|record| record.current_harness_pid(boot.as_deref())),
        }))
    }

    /// Whether a stopped record with `token` is in the registry's archive, whose entries are
    /// named `NAME-TOKEN`.
    fn archived_token(&self, token: &str) -> bool {
        let suffix = format!("-{token}");
        fs::read_dir(self.registry.join("archive")).is_ok_and(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .any(|entry| entry.file_name().to_string_lossy().ends_with(&suffix))
        })
    }

    /// Remove the designation.
    pub fn coordinator_clear(&self) -> Result<Value> {
        let _lock = self.designation_lock()?;
        let previous = read_designation(&self.registry)?;
        if previous.is_some() {
            let path = self.registry.join(DESIGNATION_FILE);
            fs::remove_file(&path)
                .map_err(|error| fail(format!("cannot remove {}: {error}", path.display())))?;
            agent::sync_directory(&self.registry)?;
        }
        self.host_index_remove();
        Ok(json!({"cleared": previous.is_some(), "previous": previous}))
    }

    #[cfg(test)]
    fn host_index_directory(&self) -> PathBuf {
        // #724: fixtures never write the real per-user index.
        self.registry
            .parent()
            .map(|parent| parent.join("coordinator-index"))
            .unwrap_or_else(|| self.registry.join("coordinator-index"))
    }

    #[cfg(not(test))]
    fn host_index_directory(&self) -> PathBuf {
        host_index_dir()
    }

    /// Refresh this registry's host-index entry from its current
    /// designated record. Best-effort by design: the designation file is
    /// the authority, the index only a discovery cache, so a failure
    /// here is reported to the caller but never fails a designation.
    pub(crate) fn host_index_refresh(&self) -> std::result::Result<PathBuf, String> {
        let records = self.readable_records().map_err(|error| error.to_string())?;
        let Some((designation, current)) = self
            .designated_record(&records)
            .map_err(|error| error.to_string())?
        else {
            return Err("no coordinator designated".to_owned());
        };
        let Some(record) = current else {
            return Err("designated coordinator has no live record".to_owned());
        };
        let registry = self.registry_text();
        let harness_cwd = PathBuf::from(&registry)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_default();
        let entry = json!({
            "schema": HOST_INDEX_SCHEMA,
            "registry": registry,
            "name": record.name,
            "token": designation.token,
            "harness_cwd": harness_cwd,
            "harness_identity": record.acting_process().map(|identity| {
                serde_json::to_value(identity).unwrap_or(Value::Null)
            }),
            "repo_origins": harness_repo_origins(Path::new(&harness_cwd)),
            "team": declared_team_for_registry(&registry),
            "set_at": designation.set_at,
            "updated_at": now_seconds(),
        });
        let directory = self.host_index_directory();
        agent::create_private_directory(&directory, "coordinator index", true, true)
            .map_err(|error| error.to_string())?;
        let path = host_index_path(&directory, &registry);
        agent::atomic_json(&path, &entry).map_err(|error| error.to_string())?;
        Ok(path)
    }

    /// Drop this registry's host-index entry, if any.
    pub(crate) fn host_index_remove(&self) {
        let path = host_index_path(&self.host_index_directory(), &self.registry_text());
        let _ = fs::remove_file(path);
    }

    /// Designate `agent_name` when `as_coordinator` asks for it, after an adopt or attach-self.
    pub(crate) fn designate_after(
        &self,
        result: &mut Value,
        agent_name: &str,
        as_coordinator: bool,
    ) {
        if !as_coordinator {
            return;
        }
        result["coordinator"] = self
            .coordinator_set(agent_name)
            .unwrap_or_else(|error| json!({"designated": false, "error": error.to_string()}));
    }

    /// Keep the designation's recorded name current after `old` was renamed `new`.
    pub(super) fn follow_rename(&self, new: &str) -> Result<()> {
        let _lock = self.designation_lock()?;
        let Some(mut designation) = read_designation(&self.registry)? else {
            return Ok(());
        };
        let record = self.read_record(new)?;
        if designation.name == new || !record.answers_to(&designation.token) {
            return Ok(());
        }
        designation.name = new.to_owned();
        agent::atomic_json(
            &self.registry.join(DESIGNATION_FILE),
            &serde_json::to_value(&designation).map_err(|error| fail(error.to_string()))?,
        )
    }

    /// Change who controls `agent_name`.
    pub fn manage(&self, agent_name: &str, action: ManageAction) -> Result<Value> {
        if matches!(action, ManageAction::Pin | ManageAction::Unpin) {
            let _lock = self.lock(agent_name)?;
            let mut record = self.load(agent_name)?;
            // Pinning skips the cap, not the pin another route holds
            // on these bytes; this save is unconditional.
            self.refuse_pinned_record("manage", &record)?;
            let previous = record.pinned_explicit();
            record.set_pinned(match action {
                ManageAction::Pin => Some(true),
                _ => None,
            });
            self.save(&record)?;
            return Ok(json!({
                "name": record.name,
                "token": record.token,
                "pinned": record.pinned_explicit(),
                "previous": previous,
            }));
        }
        let edge = match &action {
            ManageAction::Pin | ManageAction::Unpin => unreachable!("pin handled above"),
            ManageAction::Clear => None,
            ManageAction::Caller => Some(self.caller_edge().ok_or_else(|| {
                fail(
                    "cannot prove this process belongs to a registered agent (no pinned harness \
                     of this registry is among its ancestors); name the manager with --by NAME, \
                     or remove the manager with --clear",
                )
            })?),
            ManageAction::By(manager) => {
                let record = self.load(manager)?;
                Some(Edge {
                    unknown: Default::default(),
                    agent: record.name.clone(),
                    registry: self.registry_text(),
                    token: record.token,
                    proof: PROOF_ASSIGNED.to_owned(),
                })
            }
        };
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        if let Some(edge) = &edge {
            if edge.agent == record.name || record.answers_to(&edge.token) {
                return Err(fail(format!("agent {agent_name:?} cannot manage itself")));
            }
        }
        // #3015: lifecycle, then the leaf direct-report lock through
        // the save; pin and unpin above are exempt.
        let _direct_lock = self.direct_reports_lock()?;
        let (warnings, unowned) = self.manage_direct_report_warnings(
            agent_name,
            &record,
            edge.as_ref(),
            matches!(action, ManageAction::Caller),
        )?;
        let previous = record.edge(MANAGED_BY);
        record.set_edge(MANAGED_BY, edge.as_ref());
        if let Some(marker) = &unowned {
            record.set_unowned(marker.as_ref());
        }
        self.save(&record)?;
        let mut result = json!({
            "name": record.name,
            "token": record.token,
            "managed_by": edge,
            "previous": previous,
            "unowned": record.unowned().is_some(),
        });
        if !warnings.is_empty() {
            result["direct_report_warnings"] = json!(warnings);
        }
        Ok(result)
    }

    /// Name the Herdr viewer tab of `agent_name`, or clear it (#1225
    /// workspace-goal-reconciler, Phase 1): tab hygiene then ranks that tab
    /// with the agent, and `bring_forward` can keep a headless coordinator's
    /// viewer first. The tab is a view only; no pane id is read or changed.
    pub fn set_viewer_tab(&self, agent_name: &str, tab: Option<String>) -> Result<Value> {
        self.set_viewer_tab_kind(agent_name, tab, None)
    }

    /// Name the viewer tab and what it runs (`console` or `tail`, #1879).
    pub fn set_viewer_tab_kind(
        &self,
        agent_name: &str,
        tab: Option<String>,
        kind: Option<&str>,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        let previous = record.viewer_tab();
        record.set_viewer_tab(tab.as_deref());
        if previous != tab {
            // The creation time describes the old tab (#1225): its
            // starting grace must not call a dead new viewer unproven.
            // The same tab keeps its time, and removing the tab already
            // cleared it above. No new time is stamped here; the paths
            // that create a tab stamp their own.
            record.set_viewer_created_at(None);
        }
        if tab.is_some() {
            record.set_viewer_kind(kind);
        }
        if previous != tab || kind.is_some() {
            self.refuse_pinned_record("set viewer tab", &record)?;
            self.save(&record)?;
        }
        Ok(json!({
            "name": record.name,
            "viewer_tab_id": tab,
            "viewer_kind": kind,
            "previous": previous,
        }))
    }

    /// Promote a `launch_failed` record to `running` (#1793): the healer
    /// calls this only when the pinned process is proven live as its pane's
    /// foreground process, so a launch that errored after its harness came
    /// up stops reporting failure forever. Any other state is untouched.
    pub fn promote_launch_failed(&self, agent_name: &str) -> Result<bool> {
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        if record.lifecycle != "launch_failed" {
            return Ok(false);
        }
        // A journal or a departure owns the lifecycle it pinned,
        // however live the pane looks to hygiene.
        self.refuse_pinned_record("promote launch-failed lane", &record)?;
        record.lifecycle = "running".to_owned();
        record.error = None;
        self.save(&record)?;
        Ok(true)
    }

    /// The workspace a headless agent's viewer tab belongs in (#1793): the
    /// configured project workspace label resolved to an ID, else the
    /// designated coordinator's workspace, else this client's own workspace.
    pub fn viewer_workspace(&self) -> Option<String> {
        if let Ok(Some(label)) = crate::profiles::workspace_for_registry(&self.registry) {
            if let Ok(Some(id)) = self.client.workspace_id_for_label(&label) {
                return Some(id);
            }
        }
        let designated = fs::read_to_string(self.registry.join(DESIGNATION_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value["name"].as_str().map(str::to_owned));
        if let Some(name) = designated {
            if let Ok(record) = self.load(&name) {
                if let Some(workspace) = record.workspace_id.clone().or_else(|| {
                    record
                        .viewer_tab()
                        .and_then(|tab| tab.split(':').next().map(str::to_owned))
                }) {
                    return Some(workspace);
                }
            }
        }
        self.client.inherited_workspace()
    }

    /// The shell line that turns a pane into `agent_name`'s console viewer:
    /// `exec <this agentctl> --registry <registry> console NAME`. Shared by
    /// the ensure path (a fresh tab) and restore's in-place recreation of a
    /// dead viewer in its recorded tab (#2214), so both type the same line.
    fn console_viewer_command(&self, agent_name: &str) -> Result<String> {
        let executable = std::env::current_exe()
            .map_err(|error| fail(format!("locate this agentctl: {error}")))?;
        let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        Ok(format!(
            "exec {} --registry {} console {}",
            quote(&executable.display().to_string()),
            quote(&self.registry.display().to_string()),
            agent_name,
        ))
    }

    /// One agent's viewer lock (#2791): every path that may type a
    /// console, close a recorded viewer, or create and record a fresh
    /// one holds `locks/<name>.viewer.lock` from its final recheck
    /// through that typing. Watch, repair, restore, starts and the
    /// wrapper therefore cannot pass the same idle check and both type,
    /// once every wrapper runs a build that takes it: an older build
    /// does not. It is not the lifecycle lock: a caller that records a
    /// viewer takes that lock explicitly, briefly, before loading and
    /// saving (`save` itself takes no lock), and no caller holds the
    /// lifecycle lock first. A kept old name locks the renamed agent,
    /// as the lifecycle lock does.
    pub(crate) fn viewer_lock(&self, agent_name: &str) -> Result<agent_queue::fsio::HeldLock> {
        let (agent_name, file) = self.viewer_lock_file(agent_name)?;
        file.lock_exclusive()
            .map_err(|error| fail(format!("lock the viewer of {agent_name}: {error}")))?;
        // Unregistered, so threads of one process contend too; nested
        // viewer paths call the locked helpers, never this again.
        Ok(agent_queue::fsio::HeldLock::unregistered(file))
    }

    /// The resolved name and the opened, still unlocked viewer lock
    /// file of `agent_name`, shared by the blocking lock above and the
    /// console's try-lock below.
    fn viewer_lock_file(&self, agent_name: &str) -> Result<(String, File)> {
        name(agent_name)?;
        let agent_name = match self.resolve_alias(agent_name)? {
            Some((current, alias)) => {
                self.note_alias(agent_name, &alias);
                current
            }
            None => agent_name.to_owned(),
        };
        agent::create_private_directory(&self.registry, "agent registry", true, true)?;
        let locks = agent_queue::registry::locks_directory(&self.registry);
        agent::create_private_directory(&locks, "agent lock collection", false, true)?;
        let path = locks.join(format!("{agent_name}.viewer.lock"));
        let file = agent::open_private_lock(&path, "agent viewer lock")?;
        Ok((agent_name, file))
    }

    /// Record a running console's own Herdr `tab` as `agent_name`'s
    /// viewer (#1225 workspace-goal-reconciler, Phase 1), or answer
    /// `false` when a viewer pass already holds the viewer lock. The
    /// lock is only tried, never waited on: a busy lock means that
    /// pass already owns the decision — an ensure-created or in-place
    /// console commonly starts while its maker still holds it, and
    /// that maker records the tab — while a wedged pass must not park
    /// the owner's console. Only contention is busy; a broken lock
    /// file is an error the console can name. The guard stays
    /// unregistered, as [`Self::viewer_lock`]'s does, so this thread
    /// is never re-entrant, and the lock order stays viewer lock, then
    /// the brief record lock inside [`Self::set_viewer_tab_kind`].
    pub(crate) fn record_console_viewer(&self, agent_name: &str, tab: &str) -> Result<bool> {
        let (agent_name, file) = self.viewer_lock_file(agent_name)?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => {
                return Err(fail(format!("lock the viewer of {agent_name}: {error}")));
            }
        }
        let _viewer = agent_queue::fsio::HeldLock::unregistered(file);
        self.set_viewer_tab_kind(&agent_name, Some(tab.to_owned()), Some("console"))?;
        Ok(true)
    }

    /// Classify every pane of `agent_name`'s recorded viewer `tab`
    /// (#2791), for the proof and the ensure path alike.
    fn viewer_pane_states(
        &self,
        agent_name: &str,
        tab: &str,
        tab_panes: &[&crate::client::Pane],
    ) -> Vec<ViewerPaneState> {
        tab_panes
            .iter()
            .map(
                |pane| match self.client.pane_foreground_argv(&pane.pane_id) {
                    Ok(argv)
                        if argv
                            .iter()
                            .any(|argv| argv_is_console_for(argv, agent_name, &self.registry)) =>
                    {
                        ViewerPaneState::Console
                    }
                    Ok(argv)
                        if argv.iter().any(|argv| {
                            argv_is_follow_tail_for(argv, agent_name, &self.registry)
                        }) =>
                    {
                        ViewerPaneState::Tail
                    }
                    // Idle before foreign (#2791): Herdr reports an
                    // idle shell itself in the foreground, argv and
                    // all, so a nonempty non-viewer argv is foreign
                    // only on a pane proven non-idle.
                    Ok(argv) => match self.client.pane_is_idle_shell(&pane.pane_id) {
                        Ok(true) => ViewerPaneState::Idle,
                        Ok(false) if !argv.is_empty() => ViewerPaneState::Foreign,
                        Ok(false) => ViewerPaneState::NonIdle,
                        Err(error) => ViewerPaneState::Unproven(format!(
                            "viewer tab {tab} cannot be proved: {error}"
                        )),
                    },
                    Err(error) => ViewerPaneState::Unproven(format!(
                        "viewer tab {tab} cannot be proved: {error}"
                    )),
                },
            )
            .collect()
    }

    /// [`protected_tail_listing`] for one locked listing (#2733):
    /// only a protected coordinator's recorded tail is corroborated,
    /// so a deliberate repair or fresh start, and every unprotected
    /// or console viewer, keeps the ordinary rules.
    fn corroborate_protected_tail(
        &self,
        protected: bool,
        viewer_kind: Option<&str>,
        tab: &str,
        listed: usize,
    ) -> std::result::Result<(), String> {
        if !protected || viewer_kind != Some("tail") {
            return Ok(());
        }
        protected_tail_listing(
            tab,
            listed,
            &self.client.tab_info(tab).map_err(|error| error.to_string()),
        )
    }

    /// The ONE viewer path every headless start goes through (#1973, #1879, #1793):
    /// ensure `agent_name` has a Herdr tab running `agentctl console NAME` in
    /// `workspace`, recorded as its `viewer_tab_id` with kind `console`, and return
    /// that tab. Idempotent: the recorded tab is judged from every pane in it by
    /// the proof the watch uses (#2791), with a proved console of this agent as
    /// its own ownership proof and its label as the proof otherwise, so
    /// a live or unproven viewer of this agent is never duplicated and a
    /// missing, blank-shell or stale-tail viewer is replaced unless a pane
    /// runs the console itself.
    /// The viewer is a pure client over the control socket; the agent's process is
    /// never touched, so losing Herdr loses only the view. A Herdr failure is an
    /// error the caller may retry, never a reason to fail the agent itself.
    pub fn ensure_headless_viewer(&self, agent_name: &str, workspace: &str) -> Result<String> {
        self.ensure_headless_viewer_with_close(agent_name, workspace, true)
    }

    /// [`Self::ensure_headless_viewer`], with closing the replaced tab allowed only
    /// when `allow_close` (restore hygiene passes its `close_bare_shells`, #1973):
    /// without it a stale viewer is left in place and a fresh console tab is
    /// created and recorded instead.
    pub fn ensure_headless_viewer_with_close(
        &self,
        agent_name: &str,
        workspace: &str,
        allow_close: bool,
    ) -> Result<String> {
        self.ensure_headless_viewer_typed(agent_name, workspace, allow_close, false)
            .map_err(ViewerEnsureError::error)
    }

    /// [`Self::ensure_headless_viewer_with_close`] with the stage kept
    /// (#2791), for a caller that rows the outcome: an unreadable
    /// pre-action inspection is unproven, while a close, create,
    /// typing, or save error is a failure. A `protected` coordinator's
    /// live stale tail is kept by this locked proof itself (#2733),
    /// whatever an earlier census or proof saw.
    pub(crate) fn ensure_headless_viewer_typed(
        &self,
        agent_name: &str,
        workspace: &str,
        allow_close: bool,
        protected: bool,
    ) -> std::result::Result<String, ViewerEnsureError> {
        let _viewer = self.viewer_lock(agent_name)?;
        self.ensure_headless_viewer_inner(agent_name, workspace, allow_close, protected)
    }

    /// The ensure path itself; the caller holds the viewer lock.
    fn ensure_headless_viewer_inner(
        &self,
        agent_name: &str,
        workspace: &str,
        allow_close: bool,
        protected: bool,
    ) -> std::result::Result<String, ViewerEnsureError> {
        // Inspect OUTSIDE the record lock (Herdr calls can be slow); that
        // lock is taken only to re-check and record, so a wrapper hook
        // is never starved. The viewer lock is held throughout (#2791).
        // The record and pane listing are the pre-action inspection: an
        // unreadable one proves nothing, so it is typed unproven.
        let snapshot = self
            .load(agent_name)
            .map_err(ViewerEnsureError::InspectionUnproven)?;
        let recorded = snapshot.viewer_tab();
        let mut closed = false;
        if let Some(tab) = recorded.as_deref() {
            let panes = self
                .client
                .panes()
                .map_err(|error| ViewerEnsureError::InspectionUnproven(error.into()))?;
            let tab_panes: Vec<&crate::client::Pane> =
                panes.iter().filter(|pane| pane.tab_id == tab).collect();
            // #2733: a protected tail this listing missed, in whole
            // or in part, is kept exactly as recorded — an empty
            // listing without positive absence never falls through
            // to creating a console over it.
            if self
                .corroborate_protected_tail(
                    protected,
                    snapshot.viewer_kind().as_deref(),
                    tab,
                    tab_panes.len(),
                )
                .is_err()
            {
                return Ok(tab.to_owned());
            }
            if !tab_panes.is_empty() {
                let stale_tail = snapshot.viewer_kind().as_deref() == Some("tail");
                // Ownership proof, short of a proved console below: the tab
                // carries this agent's name. A recycled tab id after a reboot
                // (another agent's shell, the coordinator's tab) does not, and
                // is never closed or claimed as the viewer.
                let label = self.client.tab_label(tab);
                let ours = label.as_deref().is_ok_and(|label| label == agent_name);
                let label_unreadable = label.is_err();
                let young = snapshot.viewer_created_at().is_some_and(|at| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .is_ok_and(|now| now.as_secs_f64() - at < VIEWER_GRACE_SECONDS)
                });
                // Every pane, by the watch's own proof (#2791): an
                // idle or foreign pane listed first never hides a
                // console or other non-idle pane beside it, and a
                // stale tail split is dead unless a pane runs the
                // console itself.
                let states = self.viewer_pane_states(agent_name, tab, &tab_panes);
                let all_idle = states
                    .iter()
                    .all(|state| matches!(state, ViewerPaneState::Idle));
                let console = states
                    .iter()
                    .any(|state| matches!(state, ViewerPaneState::Console));
                let proof = viewer_proof_from_states(agent_name, tab, &states, stale_tail, young);
                // A pane provably running this agent's console for
                // this registry is its own ownership proof (#1225):
                // a hand-run console commonly sits in a shell tab
                // with another label, and keeping its tab, split or
                // not, neither closes nor renames anything. A
                // just-created all-idle tab is still starting,
                // whatever kind the record names. Otherwise a live
                // or unproven tab is claimed only when its label is
                // ours or unreadable; a readable other label is a
                // recycled id, left open while a fresh console is
                // recorded. A
                // stale or all-idle dead tab is replaced even when
                // its label cannot be read (closing it still needs
                // ours below); the only other dead shape, a sole
                // foreign pane, is left alone on an unreadable label.
                // #2733: protection judges here, in the locked proof,
                // not only in a caller's earlier one — a stale tail
                // that listing missed or saw idle is still kept, and
                // withholding the close alone would not stop a fresh
                // console being created and recorded over it.
                let keep = console
                    || (young && all_idle)
                    || (protected && matches!(&proof, HeadlessViewerProof::StaleTail(_)))
                    || match proof {
                        HeadlessViewerProof::Live | HeadlessViewerProof::Unproven(_) => {
                            ours || label_unreadable
                        }
                        HeadlessViewerProof::Dead(_) | HeadlessViewerProof::StaleTail(_) => {
                            !stale_tail && !all_idle && label_unreadable
                        }
                        HeadlessViewerProof::NoViewer => false,
                    };
                if keep {
                    return Ok(tab.to_owned());
                }
                // Keeping a viewer writes nothing, so the pin only
                // matters once this path would replace and record
                // one. Judging it before the close keeps a refusal
                // from leaving the lane with no tab at all.
                self.refuse_pinned_record("viewer ensure", &snapshot)?;
                // Replace: close ONLY a proven-ours, single-pane tab whose pane is
                // an idle shell, or (for a recorded tail viewer) provably runs
                // `agentctl tail NAME` in its foreground. A label alone never
                // proves a tail tab: hygiene label-sync renames recorded viewer
                // tabs, so a recycled id holding a live program would otherwise
                // be renamed into looking ours and then closed. A multi-pane tab
                // (a split holding someone else's live pane) is never closed.
                if let [pane] = tab_panes.as_slice() {
                    let idle = self
                        .client
                        .pane_is_idle_shell(&pane.pane_id)
                        .unwrap_or(false);
                    let runs_tail = stale_tail
                        && self
                            .client
                            .pane_foreground_argv(&pane.pane_id)
                            .unwrap_or_default()
                            .iter()
                            .any(|argv| argv_is_tail_for(argv, agent_name));
                    // The last proofs (#2807 M1'): no other record names the
                    // tab or its pane, the pane is still in the tab, and Herdr's
                    // own report, read last, shows exactly one pane, no agent
                    // status, in this workspace. The pane listing above can miss a
                    // live pane; Herdr's pane count does not.
                    let closable = allow_close
                        && ours
                        && (idle || runs_tail)
                        && self.viewer_close_proven(agent_name, tab, &pane.pane_id, workspace);
                    if closable {
                        // A close is an action: its error stays a failure.
                        self.client.close_tab(tab)?;
                        closed = true;
                    }
                }
            }
        }
        self.refuse_pinned_record("viewer ensure", &snapshot)?;
        let (tab, pane) = self
            .client
            .create_tab_with_pane(workspace, agent_name, &snapshot.cwd, &[])
            .map_err(
                |error: crate::error::AdapterError| ViewerEnsureError::CreationFailed {
                    error: error.into(),
                    closed,
                },
            )?;
        // Anything that fails after the tab exists closes it again (it is ours,
        // single-pane, labelled for this agent), so a failed ensure never leaks
        // a tab the record does not name. Typing and the record load and save
        // after it are actions, never inspection: their errors stay failures.
        let finish = |manager: &Self| -> Result<String> {
            let command = manager.console_viewer_command(agent_name)?;
            manager.client.send_text(&pane, &command)?;
            manager.client.send_keys(&pane, "Enter")?;
            // Record under the lock, re-checking first: if another starter recorded
            // a different viewer meanwhile, drop the tab just created, keep theirs.
            let _lock = manager.lock(agent_name)?;
            let mut record = manager.load(agent_name)?;
            if record.viewer_tab() != recorded {
                if let Some(theirs) = record.viewer_tab() {
                    let _ = manager.client.close_tab(&tab);
                    return Ok(theirs);
                }
            }
            // The authoritative recheck, under the record lock: a
            // journal or a departure can land while Herdr works.
            manager.refuse_pinned_record("viewer ensure", &record)?;
            record.set_viewer_tab(Some(&tab));
            record.set_viewer_kind(Some("console"));
            record.set_viewer_created_at(Some(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|now| now.as_secs_f64())
                    .unwrap_or_default(),
            ));
            manager.save(&record)?;
            Ok(tab.clone())
        };
        match finish(self) {
            Ok(tab) => Ok(tab),
            Err(error) => {
                let _ = self.client.close_tab(&tab);
                Err(ViewerEnsureError::Failed(error))
            }
        }
    }

    /// Whether no registered record other than `agent_name` names `tab` (as
    /// its tab or viewer tab) or `pane` (#2807 S8). A failed read of the names
    /// or of any record answers `false`: nothing is closed or typed into on a
    /// partial read.
    fn no_other_record_names(&self, agent_name: &str, tab: &str, pane: &str) -> bool {
        let Ok(names) = crate::restore::registered_names(&self.registry) else {
            return false;
        };
        names
            .iter()
            .filter(|name| name.as_str() != agent_name)
            .all(|name| {
                self.load(name).is_ok_and(|record| {
                    record.tab_id.as_deref() != Some(tab)
                        && record.pane_id.as_deref() != Some(pane)
                        && record.viewer_tab().as_deref() != Some(tab)
                })
            })
    }

    /// The last proofs before closing `agent_name`'s recorded viewer tab `tab`
    /// (#2807): [`Self::no_other_record_names`]; a fresh `pane get` of `pane`
    /// still places it in `tab`; and Herdr's own report on the tab, read last,
    /// shows exactly one pane, no agent status, in `workspace`. Any failed read
    /// or missing field refuses.
    fn viewer_close_proven(
        &self,
        agent_name: &str,
        tab: &str,
        pane: &str,
        workspace: &str,
    ) -> bool {
        self.no_other_record_names(agent_name, tab, pane)
            && self
                .client
                .pane_info(pane)
                .is_ok_and(|info| info.tab_id.as_deref() == Some(tab))
            && self.client.tab_info(tab).is_ok_and(|info| {
                info.pane_count == Some(1)
                    && info.agent_status.is_none()
                    && info.workspace_id.as_deref() == Some(workspace)
            })
    }

    /// [`Self::ensure_headless_viewer`] with the workspace resolved here (#1973):
    /// the recorded viewer's workspace when it names one, else
    /// [`Self::viewer_workspace`]. This is the entry `start --mode headless` and
    /// the headless wrapper itself call, so no start path can forget the tab.
    pub fn ensure_headless_console_tab(&self, agent_name: &str) -> Result<String> {
        self.ensure_headless_console_tab_with_close(agent_name, true, false)
    }

    /// The wrapper's periodic ensure (#2733): automatic, so a protected
    /// coordinator's stale tail is kept as found by the ensure path's
    /// own locked proof (no earlier proof to miss it) and no protected
    /// tab is ever closed to replace it. On Herdr, whose tab report
    /// can corroborate the listing, a missing or proven-dead viewer
    /// still heals; tmux has no tab report, so a protected tail
    /// there stays permanently unproven to automatic paths and
    /// needs a deliberate repair. An unreadable `restore.json` leaves the
    /// protected set unproven, so this errors and the wrapper backs
    /// off instead of healing by the ordinary rules. A deliberate
    /// start or `repair` keeps the ordinary path.
    pub(crate) fn ensure_headless_console_tab_automatic(&self, agent_name: &str) -> Result<String> {
        let protected =
            crate::restore::protected_coordinators_in_registry(self.client, self, &self.registry)?
                .contains(agent_name);
        self.ensure_headless_console_tab_with_close(agent_name, !protected, protected)
    }

    /// [`Self::ensure_headless_console_tab`], closing a replaced viewer tab only
    /// when `allow_close` (#2807 S17: restore passes its hygiene switches).
    pub(crate) fn ensure_headless_console_tab_with_close(
        &self,
        agent_name: &str,
        allow_close: bool,
        protected: bool,
    ) -> Result<String> {
        let _viewer = self.viewer_lock(agent_name)?;
        self.ensure_headless_console_tab_locked(agent_name, allow_close, protected)
            .map_err(ViewerEnsureError::error)
    }

    /// [`Self::ensure_headless_console_tab_with_close`]; the caller
    /// holds the viewer lock. The record read that resolves the
    /// workspace is pre-action inspection (#2791), as is the ensure
    /// path's own, in the fallback workspace too unless the first
    /// attempt already closed the recorded tab; knowing no
    /// workspace, and every action error, stays a failure.
    fn ensure_headless_console_tab_locked(
        &self,
        agent_name: &str,
        allow_close: bool,
        protected: bool,
    ) -> std::result::Result<String, ViewerEnsureError> {
        let record = self
            .load(agent_name)
            .map_err(ViewerEnsureError::InspectionUnproven)?;
        let workspace = record
            .viewer_tab()
            .and_then(|tab| tab.split(':').next().map(str::to_owned))
            .filter(|workspace| !workspace.is_empty())
            .or_else(|| self.viewer_workspace())
            .ok_or_else(|| {
                ViewerEnsureError::Failed(fail(format!(
                    "no Herdr workspace is known for the console tab of {agent_name:?}; \
                     start it from a Herdr pane or designate a coordinator first"
                )))
            })?;
        // A recorded workspace that no longer exists (reboot, workspace closed)
        // falls back to the currently resolved viewer workspace — but only when
        // creating the tab there failed at all; a later failure has already
        // closed the tab it created and is reported as-is (#1973).
        match self.ensure_headless_viewer_inner(agent_name, &workspace, allow_close, protected) {
            Err(ViewerEnsureError::CreationFailed { error, closed }) => {
                match self.viewer_workspace() {
                    Some(fallback) if fallback != workspace => {
                        match self.ensure_headless_viewer_inner(
                            agent_name,
                            &fallback,
                            allow_close,
                            protected,
                        ) {
                            // The close already changed the viewer, so
                            // an unreadable fallback inspection is not
                            // pre-action unproven (#2791); with nothing
                            // closed it stays unproven.
                            Err(ViewerEnsureError::InspectionUnproven(error)) if closed => {
                                Err(ViewerEnsureError::Failed(error))
                            }
                            outcome => outcome,
                        }
                    }
                    _ => Err(ViewerEnsureError::CreationFailed { error, closed }),
                }
            }
            outcome => outcome,
        }
    }

    /// Prove the recorded viewer tab of a headless agent is live (#2214
    /// agentctl-restore-headless-viewer-tab, #2791), without touching
    /// anything: the tab exists and a pane in it provably runs
    /// `agentctl console NAME` or `agentctl tail NAME --follow` for this
    /// registry, or a split in it holds a proven non-idle pane. A
    /// recorded tail viewer with any non-idle pane is stale, never live
    /// (the console is the paved view), unless a pane provably runs the
    /// console itself. An idle shell, a missing tab, or a sole pane
    /// running something else is `Dead`; a state nothing can prove
    /// (unreadable foreground, a just-created viewer still starting) is
    /// `Unproven`, never a reason to touch the tab.
    pub(crate) fn headless_viewer_proof(
        &self,
        agent_name: &str,
    ) -> Result<(Option<String>, HeadlessViewerProof)> {
        self.headless_viewer_proof_with_protection(agent_name, false)
    }

    /// [`Self::headless_viewer_proof`], corroborating the listing
    /// with Herdr's tab report when `protected` and the record names
    /// a tail (#2733, [`protected_tail_listing`]): a listing that
    /// missed the tail is `Unproven`, never `Dead`.
    pub(crate) fn headless_viewer_proof_with_protection(
        &self,
        agent_name: &str,
        protected: bool,
    ) -> Result<(Option<String>, HeadlessViewerProof)> {
        let record = self.load(agent_name)?;
        if record.viewer_tab().is_none() {
            return Ok((None, HeadlessViewerProof::NoViewer));
        }
        let panes = self.client.panes()?;
        self.headless_viewer_proof_in(&record, &panes, protected)
    }

    /// [`Self::headless_viewer_proof`] judged from a census the caller
    /// already took (#3091 review): doctor used to run a fresh
    /// `panes()` per viewer agent on top of its own, so a slow Herdr
    /// paid the bound once per record and rows could disagree about
    /// one tab. The per-pane foreground proofs still read live.
    pub(super) fn headless_viewer_proof_in(
        &self,
        record: &AgentRecord,
        panes: &[crate::client::Pane],
        protected: bool,
    ) -> Result<(Option<String>, HeadlessViewerProof)> {
        let agent_name = &record.name;
        let Some(tab) = record.viewer_tab() else {
            return Ok((None, HeadlessViewerProof::NoViewer));
        };
        let tab_panes: Vec<&crate::client::Pane> =
            panes.iter().filter(|pane| pane.tab_id == tab).collect();
        if let Err(reason) = self.corroborate_protected_tail(
            protected,
            record.viewer_kind().as_deref(),
            &tab,
            tab_panes.len(),
        ) {
            return Ok((Some(tab), HeadlessViewerProof::Unproven(reason)));
        }
        if tab_panes.is_empty() {
            return Ok((
                Some(tab.clone()),
                HeadlessViewerProof::Dead(format!("recorded viewer tab {tab} does not exist")),
            ));
        }
        let young = crate::tabs::viewer_is_young(
            record.viewer_created_at(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|now| now.as_secs_f64())
                .unwrap_or_default(),
        );
        let states = self.viewer_pane_states(agent_name, &tab, &tab_panes);
        let proof = viewer_proof_from_states(
            agent_name,
            &tab,
            &states,
            record.viewer_kind().as_deref() == Some("tail"),
            young,
        );
        Ok((Some(tab), proof))
    }

    /// Recreate a headless agent's dead viewer (#2214), through the same
    /// ensure path as every headless start (#1973): an idle shell in the
    /// recorded tab is turned into the console in place (the record keeps
    /// naming that tab); any other dead state goes through
    /// [`Self::ensure_headless_console_tab`], which creates, replaces, or
    /// leaves a tab and records the outcome. The final proof, any
    /// in-place recheck and typing, the ensure path, and the reproof of
    /// a tab the ensure path kept all run under the agent's viewer lock
    /// (#2791). A live viewer is returned untouched and an unproven one
    /// is a typed outcome, never a generic error: nothing is typed into
    /// a pane whose state is unknown, and no harness process is ever
    /// started or restarted here — the console is a pure client.
    pub(crate) fn recreate_headless_viewer(
        &self,
        agent_name: &str,
        allow_close: bool,
    ) -> Result<(Option<String>, ViewerRecreation)> {
        self.recreate_headless_viewer_in_workspace(agent_name, allow_close, false, None)
    }

    /// [`Self::recreate_headless_viewer`], creating a fresh tab only in
    /// `workspace` when one is named (#2791: the watch passes the own
    /// workspace its census proved, never a workspace resolved afresh;
    /// `repair` and restore name none and keep the recorded workspace).
    /// An in-place recreation likewise stays inside a named workspace.
    /// A `protected` coordinator's stale tail is kept by the proofs
    /// under the lock themselves (#2733) — the first, the ensure
    /// path's, and the reproof of a kept tab — so a caller's earlier
    /// proof that errored, listed nothing, or saw it idle can never
    /// heal it; only a proven-dead viewer recreates.
    pub(crate) fn recreate_headless_viewer_in_workspace(
        &self,
        agent_name: &str,
        allow_close: bool,
        protected: bool,
        workspace: Option<&str>,
    ) -> Result<(Option<String>, ViewerRecreation)> {
        let _viewer = self.viewer_lock(agent_name)?;
        let (recorded, proof) =
            match self.headless_viewer_proof_with_protection(agent_name, protected) {
                Ok(found) => found,
                Err(error) => return Ok((None, ViewerRecreation::Unproven(error.to_string()))),
            };
        match proof {
            HeadlessViewerProof::Live => Ok((recorded, ViewerRecreation::AlreadyLive)),
            HeadlessViewerProof::Unproven(reason) => {
                Ok((recorded, ViewerRecreation::Unproven(reason)))
            }
            HeadlessViewerProof::NoViewer => Ok((
                None,
                ViewerRecreation::Unproven(format!(
                    "agent {agent_name:?} records no viewer tab to recreate"
                )),
            )),
            HeadlessViewerProof::StaleTail(reason) if protected => {
                Ok((recorded, ViewerRecreation::StaleTailProtected(reason)))
            }
            HeadlessViewerProof::Dead(_) | HeadlessViewerProof::StaleTail(_) => {
                // A live or unproven viewer stays untouched above.
                // Recreating a dead one records the outcome, so a
                // pinned record refuses before anything is typed.
                let pinned = self.load(agent_name)?;
                self.refuse_pinned_record("viewer recreation", &pinned)?;
                let tab = recorded.unwrap_or_default();
                // In place when the recorded tab is ours, holds exactly
                // one pane, and that pane is a proven idle shell: type the
                // console line into it, as an operator would by hand.
                let panes = match self.client.panes() {
                    Ok(panes) => panes,
                    Err(error) => {
                        return Ok((Some(tab), ViewerRecreation::Unproven(error.to_string())));
                    }
                };
                let tab_panes: Vec<&crate::client::Pane> =
                    panes.iter().filter(|pane| pane.tab_id == tab).collect();
                // #2733: this re-listing is corroborated too, so an
                // idle sibling listed alone is never typed into or
                // re-recorded as the console while Herdr counts the
                // tail beside it.
                let viewer_kind = match self.load(agent_name) {
                    Ok(record) => record.viewer_kind(),
                    Err(error) => {
                        return Ok((Some(tab), ViewerRecreation::Unproven(error.to_string())));
                    }
                };
                if let Err(reason) = self.corroborate_protected_tail(
                    protected,
                    viewer_kind.as_deref(),
                    &tab,
                    tab_panes.len(),
                ) {
                    return Ok((Some(tab), ViewerRecreation::Unproven(reason)));
                }
                let ours = self
                    .client
                    .tab_label(&tab)
                    .is_ok_and(|label| label == agent_name);
                // Never type into a pane another record names (#2807 S15).
                if ours
                    && tab_panes.len() == 1
                    && workspace.is_none_or(|own| tab_panes[0].workspace_id == own)
                    && self.no_other_record_names(agent_name, &tab, &tab_panes[0].pane_id)
                {
                    let pane = tab_panes[0];
                    if self
                        .client
                        .pane_is_idle_shell(&pane.pane_id)
                        .unwrap_or(false)
                    {
                        let command = self.console_viewer_command(agent_name)?;
                        self.client.send_text(&pane.pane_id, &command)?;
                        self.client.send_keys(&pane.pane_id, "Enter")?;
                        let _lock = self.lock(agent_name)?;
                        let mut record = self.load(agent_name)?;
                        if record.viewer_tab().as_deref() == Some(tab.as_str()) {
                            self.refuse_pinned_record("viewer recreation", &record)?;
                            record.set_viewer_kind(Some("console"));
                            record.set_viewer_created_at(Some(
                                SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|now| now.as_secs_f64())
                                    .unwrap_or_default(),
                            ));
                            self.save(&record)?;
                        }
                        return Ok((Some(tab), ViewerRecreation::InRecordedTab));
                    }
                }
                // The ensure path's own pre-action inspection is typed
                // too (#2791): unreadable is unproven here, while a
                // close, create, typing, or save error propagates as
                // the failure it is.
                let ensured = match match workspace {
                    Some(own) => {
                        self.ensure_headless_viewer_inner(agent_name, own, allow_close, protected)
                    }
                    None => {
                        self.ensure_headless_console_tab_locked(agent_name, allow_close, protected)
                    }
                } {
                    Ok(tab) => tab,
                    Err(ViewerEnsureError::InspectionUnproven(error)) => {
                        return Ok((Some(tab), ViewerRecreation::Unproven(error.to_string())));
                    }
                    Err(error) => return Err(error.error()),
                };
                // A kept tab is reproved here, still under the viewer
                // lock (#2791): unproven or unreadable is typed
                // unproven, never a failure a caller could alert on.
                let how = if ensured != tab {
                    ViewerRecreation::EnsuredNew
                } else {
                    match self.headless_viewer_proof_with_protection(agent_name, protected) {
                        Ok((_, HeadlessViewerProof::Live)) => ViewerRecreation::EnsuredExisting,
                        Ok((_, HeadlessViewerProof::StaleTail(reason))) if protected => {
                            ViewerRecreation::StaleTailProtected(reason)
                        }
                        Ok((
                            _,
                            HeadlessViewerProof::Dead(reason)
                            | HeadlessViewerProof::StaleTail(reason),
                        )) => ViewerRecreation::StillDead(reason),
                        Ok((_, HeadlessViewerProof::Unproven(reason))) => {
                            ViewerRecreation::Unproven(reason)
                        }
                        Ok((_, HeadlessViewerProof::NoViewer)) => ViewerRecreation::Unproven(
                            format!("agent {agent_name:?} no longer records a viewer tab"),
                        ),
                        Err(error) => ViewerRecreation::Unproven(error.to_string()),
                    }
                };
                Ok((Some(ensured), how))
            }
        }
    }

    /// `agentctl repair NAME` for a running headless record (#2791):
    /// prove its recorded viewer and recreate a proven-dead one in the
    /// recorded workspace. One schema for every answer,
    /// `{name, state, viewer_tab_id, reason}`: `live` (untouched),
    /// `recreated` (with the dead reason it healed), `no-viewer`, or
    /// `unproven` (untouched, with the proof's reason). No harness
    /// process is started or restarted. The caller branches here before
    /// any lifecycle lock, because recreation takes that lock itself.
    pub(crate) fn repair_headless_viewer(&self, agent_name: &str) -> Result<Value> {
        let recorded = self.load(agent_name)?.viewer_tab();
        let (tab, proof) = match self.headless_viewer_proof(agent_name) {
            Ok(found) => found,
            Err(error) => {
                return Ok(json!({
                    "name": agent_name, "state": "unproven",
                    "viewer_tab_id": recorded, "reason": error.to_string(),
                }));
            }
        };
        Ok(match proof {
            HeadlessViewerProof::Live => json!({
                "name": agent_name, "state": "live",
                "viewer_tab_id": tab, "reason": Value::Null,
            }),
            HeadlessViewerProof::NoViewer => json!({
                "name": agent_name, "state": "no-viewer", "viewer_tab_id": Value::Null,
                "reason": format!("agent {agent_name:?} records no viewer tab to recreate"),
            }),
            HeadlessViewerProof::Unproven(reason) => json!({
                "name": agent_name, "state": "unproven",
                "viewer_tab_id": tab, "reason": reason,
            }),
            HeadlessViewerProof::Dead(reason) | HeadlessViewerProof::StaleTail(reason) => {
                let (now, how) = self.recreate_headless_viewer(agent_name, true)?;
                match how {
                    ViewerRecreation::AlreadyLive => json!({
                        "name": agent_name, "state": "live",
                        "viewer_tab_id": now.or(tab), "reason": Value::Null,
                    }),
                    ViewerRecreation::Unproven(reason) => json!({
                        "name": agent_name, "state": "unproven",
                        "viewer_tab_id": now.or(tab), "reason": reason,
                    }),
                    ViewerRecreation::StillDead(reason)
                    | ViewerRecreation::StaleTailProtected(reason) => {
                        return Err(fail(format!(
                            "viewer for {agent_name} was not recreated: {reason}"
                        )));
                    }
                    _ => json!({
                        "name": agent_name, "state": "recreated",
                        "viewer_tab_id": now, "reason": reason,
                    }),
                }
            }
        })
    }

    /// One `headless_viewers` report row for restore (#2214): prove the
    /// recorded viewer of `agent_name`, and unless `dry_run`, recreate a
    /// dead one through [`Self::recreate_headless_viewer`]. `None` when
    /// the record names no viewer tab. States: `live`, `dead` (dry run
    /// only), `unproven`, `recreated`, `failed` — an unproven viewer is
    /// never failed or touched (#2791), and no row ever starts or
    /// restarts a harness process.
    #[cfg(test)]
    pub(crate) fn restore_headless_viewer(&self, agent_name: &str, dry_run: bool) -> Option<Value> {
        self.restore_headless_viewer_with_close(agent_name, dry_run, true, false)
    }

    /// [`Self::restore_headless_viewer`], closing a replaced viewer tab only
    /// when `allow_close` (#2807 S17). A `protected` coordinator's stale
    /// tail is reported `stale-tail-protected` and never replaced here
    /// (#2733); the caller also withholds `allow_close` for it, so a
    /// proven-dead viewer heals without closing its tab.
    pub(crate) fn restore_headless_viewer_with_close(
        &self,
        agent_name: &str,
        dry_run: bool,
        allow_close: bool,
        protected: bool,
    ) -> Option<Value> {
        let (tab, proof) = match self.headless_viewer_proof_with_protection(agent_name, protected) {
            Ok(found) => found,
            Err(error) => {
                return Some(json!({
                    "name": agent_name,
                    "state": "unproven",
                    "reason": error.to_string(),
                }));
            }
        };
        let tab = tab?;
        let mut row = json!({"name": agent_name, "viewer_tab_id": tab});
        match proof {
            HeadlessViewerProof::Live => row["state"] = json!("live"),
            HeadlessViewerProof::NoViewer => return None,
            HeadlessViewerProof::Unproven(reason) => {
                row["state"] = json!("unproven");
                row["reason"] = json!(reason);
            }
            HeadlessViewerProof::StaleTail(reason) if protected => {
                row["state"] = json!("stale-tail-protected");
                row["reason"] = json!(format!(
                    "{reason}; protected coordinator, replaced only by a deliberate turnover"
                ));
            }
            HeadlessViewerProof::Dead(reason) | HeadlessViewerProof::StaleTail(reason) => {
                if dry_run {
                    row["state"] = json!("dead");
                    row["reason"] = json!(reason);
                } else {
                    match self.recreate_headless_viewer_in_workspace(
                        agent_name,
                        allow_close,
                        protected,
                        None,
                    ) {
                        Ok((now, how)) => {
                            if let Some(now) = now {
                                row["viewer_tab_id"] = json!(now);
                            }
                            match how {
                                ViewerRecreation::AlreadyLive => row["state"] = json!("live"),
                                ViewerRecreation::Unproven(reason) => {
                                    row["state"] = json!("unproven");
                                    row["reason"] = json!(reason);
                                }
                                ViewerRecreation::StaleTailProtected(reason) => {
                                    row["state"] = json!("stale-tail-protected");
                                    row["reason"] = json!(format!(
                                        "{reason}; protected coordinator, replaced only by a deliberate turnover"
                                    ));
                                }
                                ViewerRecreation::StillDead(reason) => {
                                    row["state"] = json!("failed");
                                    row["reason"] = json!(reason);
                                }
                                _ => row["state"] = json!("recreated"),
                            }
                        }
                        Err(error) => {
                            row["state"] = json!("failed");
                            row["reason"] = json!(error.to_string());
                        }
                    }
                }
            }
        }
        Some(row)
    }

    /// Read, set, or clear what `agent_name` is for (#1342 agent-purpose-line).
    /// With neither `text` nor `clear` this only reads. Setting or clearing
    /// writes the record once and never prompts the agent; `goal` is untouched.
    pub fn purpose(&self, agent_name: &str, text: Option<&str>, clear: bool) -> Result<Value> {
        if !clear && text.is_none() {
            let record = self.load(agent_name)?;
            let purpose = record.purpose();
            return Ok(json!({
                "name": record.name,
                "purpose": purpose,
                "previous": purpose,
            }));
        }
        let new = if clear {
            None
        } else {
            Some(validated_purpose(text.unwrap_or_default())?)
        };
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        let previous = record.purpose();
        if previous != new {
            self.refuse_pinned_record("purpose", &record)?;
            record.set_purpose(new.as_deref());
            self.save(&record)?;
        }
        Ok(json!({
            "name": record.name,
            "purpose": new,
            "previous": previous,
        }))
    }

    /// The recorded purpose of `agent_name`, for display surfaces that hold a
    /// manager (the headless console banner); `None` when unset or unreadable.
    pub(crate) fn purpose_of(&self, agent_name: &str) -> Option<String> {
        self.load(agent_name).ok()?.purpose()
    }

    /// Mark `agent_name` standing or not (#901 watch-standing-agents): `watch-agents` then
    /// reports no idle-without-verdict episode for it, and every other notice stays. The flag is
    /// part of the record, so it follows the agent through rename, restore and revive.
    pub fn set_standing(&self, agent_name: &str, standing: bool) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        // The cap leaf inside the lifecycle lock, as every role
        // writer owes: clearing a stamp changes who can hold
        // reports, so a start's locked snapshot must see it whole.
        let _cap = self.cap_leaf_lock()?;
        let mut record = self.load(agent_name)?;
        // Standing may clear a finished stamp in the same write,
        // which is exactly the rewrite a standing journal and a
        // stop route both forbid. The refusal stands even for a
        // no-op, as the departure half always did.
        self.refuse_pinned_record("set --standing", &record)?;
        let previous = record.standing();
        record.set_standing(standing);
        // Standing clears a stamp in the same write, without
        // bringing any reports back: they were rewritten then.
        let cleared = standing && record.finished().is_some();
        if cleared {
            record.set_finished(None);
        }
        if previous != standing || cleared {
            self.save(&record)?;
        }
        Ok(json!({
            "name": record.name,
            "standing": standing,
            "previous": previous,
        }))
    }

    /// Pull the harness's effort form out of a set vector (#2558 policy):
    /// effort is structured, so an allowed effort change updates the
    /// record's reasoning_effort and leaves the base clean. Returns the
    /// level found, if any.
    fn extract_effort(harness: &str, next: &mut Vec<String>) -> Result<Option<String>> {
        let mut level = None;
        let mut out = Vec::with_capacity(next.len());
        let mut items = next.iter().peekable();
        while let Some(item) = items.next() {
            let found = match harness {
                "claude" => item
                    .strip_prefix("--effort=")
                    .map(str::to_owned)
                    .or_else(|| {
                        (item == "--effort")
                            .then(|| items.next().cloned())
                            .flatten()
                    }),
                "muse" => item
                    .strip_prefix("--reasoning-effort=")
                    .map(str::to_owned)
                    .or_else(|| {
                        (item == "--reasoning-effort")
                            .then(|| items.next().cloned())
                            .flatten()
                    }),
                "codex" => item
                    .strip_prefix("--config=")
                    .and_then(|value| value.strip_prefix("model_reasoning_effort="))
                    .map(str::to_owned)
                    .or_else(|| {
                        ((item == "-c" || item == "--config")
                            && items
                                .peek()
                                .is_some_and(|value| value.starts_with("model_reasoning_effort=")))
                        .then(|| {
                            items.next().and_then(|value| {
                                value
                                    .strip_prefix("model_reasoning_effort=")
                                    .map(str::to_owned)
                            })
                        })
                        .flatten()
                    }),
                _ => None,
            };
            // A codex -c with another key is not effort: keep both tokens.
            if found.is_none() && harness == "codex" && (item == "-c" || item == "--config") {
                out.push(item.clone());
                if let Some(value) = items.next() {
                    out.push(value.clone());
                }
                continue;
            }
            match found {
                Some(value) => level = Some(value),
                None => out.push(item.clone()),
            }
        }
        if let Some(value) = &level {
            crate::profiles::validate_effort(harness, value)?;
        }
        *next = out;
        Ok(level)
    }

    /// Compose a launch vector the way start does (#2558 round 4):
    /// structured effort, then the base, then harness_arguments with the
    /// harness's own prefixes (Codex --no-alt-screen, -c
    /// allow_login_shell=false under a non-login launch environment).
    fn composed_launch(&self, record: &AgentRecord, base: &[String]) -> Result<Vec<String>> {
        let effort = record.reasoning_effort.clone().or_else(|| {
            self.profile_for_record(record)
                .and_then(|profile| profile.reasoning_effort.clone())
        });
        let mut extra = crate::profiles::reasoning_arguments(&record.harness, effort.as_deref())?;
        extra.extend(base.iter().cloned());
        if record.harness == "codex"
            && self
                .project_launch_env()?
                .as_ref()
                .is_some_and(crate::profiles::LaunchEnv::codex_needs_non_login_shell)
            && !extra.iter().any(|item| item.contains("allow_login_shell"))
        {
            extra.extend(["-c".to_owned(), "allow_login_shell=false".to_owned()]);
        }
        super::harness_arguments(
            &record.harness,
            record.declared_model().as_deref(),
            None,
            &extra,
        )
    }

    /// Change a registered agent's launch arguments (#2558): see
    /// [`LaunchArgsChange`]. Takes effect at the next launch or restart.
    /// Refuses the designated coordinator; see [`Self::set_launch_args_allowing`].
    pub fn set_launch_args(&self, agent_name: &str, change: &LaunchArgsChange) -> Result<Value> {
        self.set_launch_args_allowing(agent_name, change, false)
    }

    /// [`Self::set_launch_args`], changing the designated coordinator's
    /// arguments too when `allow_coordinator` is set. A changed record is
    /// stamped, and an agentctl build without overrides skips stamped records
    /// in its registry scans, so its coordinator and caller lookups would stop
    /// finding the coordinator. A clear is never refused for the
    /// designation, since it removes the stamp; a journal or a
    /// departure pinning the record still refuses it, a restart
    /// journal that won't read included.
    pub fn set_launch_args_allowing(
        &self,
        agent_name: &str,
        change: &LaunchArgsChange,
        allow_coordinator: bool,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        // The lock resolved a kept old name, so the journal refusal
        // asks under the current one (#3437 review): the raw name found
        // no journal, and the load then met the bare incomplete
        // refusal with no set beside it.
        let agent_name = self.canonicalise(agent_name)?;
        let agent_name = agent_name.as_str();
        // An interrupted revive finishes from its journal, which would
        // overwrite this change: refuse by name, as refresh-profile
        // does, with the journal's custody beside the reason.
        if let Some(error) = self.pending_journal_refusal(
            agent_name,
            |token| {
                format!(
                    "agent '{agent_name}' has an interrupted revive; run `agentctl revive {agent_name} --expected-token {token}` to finish it before changing its launch arguments"
                )
            },
        )? {
            return Err(error);
        }
        let mut record = self.load(agent_name)?;
        // A pipe at the lane's own restart journal refuses here too
        // (#3437 review), clear included: the change writes the
        // record beside a journal nobody could judge. That check
        // runs before the pin below, because the pin's strict set
        // reader can only call the pipe an invalid journal, while
        // this one names the sound half of the lane's custody beside
        // it. Neither check writes anything.
        let (captured, journal_refusal) = self.record_custody_beside_its_journal(&record);
        if let Some(error) = journal_refusal {
            return Err(error);
        }
        // An interrupted revive, rename, or restart finishes from
        // its journal. Only the revive journal pins these bytes by
        // digest, while the others reserve the name and still owe
        // their operation, and a departure leaves the record to its
        // stop route. Either refuses
        // by the record's own name, since an alias the caller typed
        // isn't the name a journal reserves. A readable restart
        // journal refuses on the same terms as a damaged one —
        // custody reading it cleanly earns this change no exemption
        // — and the set captured beside the record rides in the
        // refusal.
        self.refuse_pinned_record("set launch arguments", &record)
            .map_err(|error| {
                super::revive::name_custody_in_error(error, &captured.unrestored, &captured.damage)
            })?;
        if record.lifecycle == "starting" {
            return Err(fail(format!(
                "agent {agent_name:?} is starting (lifecycle 'starting'); wait for its launch to finish, or stop it if the launch is wedged, before changing its launch arguments"
            )));
        }
        // Narrowed scope (#2558 round 4): only profiled interactive
        // records with a launch spec, and headless records, can prove
        // their next launch end to end. Everything else refuses by name.
        if record.nested.is_some() {
            return Err(fail(format!(
                "agent {agent_name:?} is stored in the nested record form; migrate or recreate the lane with a profile to change its launch arguments"
            )));
        }
        if !record.is_headless() && record.profile.is_none() {
            return Err(fail(format!(
                "agent {agent_name:?} was not started from a launch profile; recreate the lane with a profile (agentctl start {agent_name} --profile <name>) to change its launch arguments"
            )));
        }
        if !record.is_headless() && record.profile.is_some() && record.launch_spec.is_none() {
            return Err(fail(format!(
                "agent {agent_name:?} was started from a launch profile but has no launch spec; stop it and start it again so a spec is recorded, then change its launch arguments"
            )));
        }
        // Reader skew (round 13): refuse the designated coordinator before
        // anything is written, unless the caller allows it. Only a change
        // that stamps the record reads the designation: a clear (the
        // rollback) is never blocked by an unreadable designation file, and
        // a headless record carries no stamp, so older builds still read it.
        let designated = !matches!(change, LaunchArgsChange::Clear)
            && !record.is_headless()
            && read_designation(&self.registry)?
                .is_some_and(|designation| record.answers_to(&designation.token));
        if designated && !allow_coordinator {
            return Err(fail(format!(
                "agent {agent_name:?} is the designated coordinator: set stamps its record, and an agentctl build without launch-argument overrides skips stamped records, so its coordinator and caller lookups (an older chat bridge or watcher, say) would stop finding this agent; nothing was changed. Pass --allow-coordinator once every agentctl reading this registry has the change"
            )));
        }
        // Captured before anything below assigns an override or moves the
        // effort (round-12 MUST): the effort a clear of the EXISTING
        // override chain would restore, if any.
        let carried_effort_origin = effort_a_clear_restores(&record);
        if let LaunchArgsChange::Clear = change {
            // No override: the lane already launches its base arguments.
            // Such a clear changes nothing and logs nothing, so it can
            // never become the effort source of a later clear.
            let Some(previous) = record.args_override.clone() else {
                return Ok(super::launch_spec::redact_document(&json!({
                    "name": record.name,
                    "arguments": record.arguments,
                    "previous": Vec::<String>::new(),
                    "cleared": false,
                    "previous_effort": record.reasoning_effort,
                    "declared_effort": record.reasoning_effort,
                })));
            };
            // Back to the base: drop the override and rebuild the record
            // vector and the spec tail from the profile's current argv
            // (or the recorded user arguments), composed as a launch does.
            record.args_override = None;
            let base = match record.profile.clone() {
                Some(profile_name) => {
                    let root = self.configuration_root_for_record(&record, false)?;
                    let (_, profiles) = crate::profiles::load_profiles(&root, true)?;
                    profiles
                        .get(&profile_name)
                        .map(|profile| profile.argv.clone())
                        .or_else(|| record.user_args.clone())
                }
                None => record.user_args.clone(),
            };
            let Some(base) = base else {
                return Err(fail(format!(
                    "agent {agent_name:?} has no recorded user arguments or launch profile to clear back to; restart the lane so they are recorded"
                )));
            };
            // Effort reverts only through the override chain's own log
            // (round-12 MUST): to the effort before the chain's sets, when
            // the last change was a SET and the lane's effort still equals
            // what it recorded. A clear's entry is never a source, and a
            // set-effort since that set is kept.
            let effort_before_clear = record.reasoning_effort.clone();
            if let Some(origin) = carried_effort_origin {
                record.reasoning_effort = origin;
            }
            // As set-effort does: a recorded switch supersedes an observed
            // fallback until the next launch reports one again.
            if record.reasoning_effort != effort_before_clear {
                record.effective_reasoning_effort = None;
            }
            record.args_change = Some(json!({
                "change": CHANGE_CLEAR,
                "by": std::env::var("AGENTCTL_AGENT").unwrap_or_else(|_| "cli".to_owned()),
                "at": SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0.0, |elapsed| elapsed.as_secs_f64()),
                "previous": previous.clone(),
                "arguments": base.clone(),
                "previous_reasoning_effort": effort_before_clear,
                "reasoning_effort": record.reasoning_effort,
            }));
            let composed = self.composed_launch(&record, &base)?;
            // Never render lean here (round-12 MUST): lean rendering
            // writes the live lane's settings file and names this
            // command's executable in its hook; the next real launch
            // renders it.
            let composed = self.render_relaunch_arguments(&record, composed, false)?;
            record.arguments = composed.clone();
            rewrite_spec_tail(&mut record, &composed);
            // Back to the v1 stamp: older builds read this record again.
            // (A headless record has no spec to stamp; an older build keeps
            // unknown keys on save and relaunches it from its recorded
            // vector. The CLI help names the rollout rule.)
            if let Some(spec) = record
                .launch_spec
                .as_mut()
                .and_then(|spec| spec.as_object_mut())
            {
                spec.insert(
                    "schema".to_owned(),
                    Value::String(super::launch_spec::SCHEMA.to_owned()),
                );
            }
            self.save(&record)?;
            // Effort changes are intentional and visible (owner rule 319).
            return Ok(super::launch_spec::redact_document(&json!({
                "name": record.name,
                "arguments": record.arguments,
                "previous": previous,
                "cleared": true,
                "previous_effort": effort_before_clear,
                "declared_effort": record.reasoning_effort,
            })));
        }
        // The base the change edits (#2558 redesign): the existing
        // override, else the profile's argv, else the arguments the
        // caller originally passed to start. Never the rendered launch
        // vector (selector, structured model/effort and rendered MCP
        // arguments are re-derived at every relaunch).
        let profile_argv: Option<Vec<String>> = match record.profile.as_deref() {
            Some(profile_name) => {
                let root = self.configuration_root_for_record(&record, false)?;
                let (_, profiles) = crate::profiles::load_profiles(&root, true)?;
                Some(
                    profiles
                        .get(profile_name)
                        .ok_or_else(|| {
                            fail(format!(
                                "launch profile {profile_name:?} is no longer defined; restore it or use --args after clearing the profile"
                            ))
                        })?
                        .argv
                        .clone(),
                )
            }
            None => None,
        };
        let base: Vec<String> = if record.is_headless() {
            match (&record.args_override, &record.user_args) {
                (Some(existing), _) => existing.clone(),
                (None, Some(user)) => user.clone(),
                (None, None) => match change {
                    LaunchArgsChange::Replace(argv) => argv.clone(),
                    _ => {
                        return Err(fail(format!(
                            "agent {agent_name:?} has no recorded user arguments; use --args to set them whole, or restart the lane so they are recorded"
                        )))
                    }
                },
            }
        } else {
            match (&record.args_override, &profile_argv, &record.user_args) {
            (Some(existing), _, _) => existing.clone(),
            (None, Some(argv), _) => argv.clone(),
            (None, None, Some(user)) => user.clone(),
            (None, None, None) => match change {
                LaunchArgsChange::Replace(argv) => argv.clone(),
                _ => {
                    return Err(fail(format!(
                        "agent {agent_name:?} has no recorded user arguments (it predates them); use --args to set its launch arguments whole"
                    )))
                }
            },
            }
        };
        // The allow-list comparison base: what the agent launches with
        // today, never the requested vector (MUST1). A record with no
        // override, profile argv or user arguments compares against its
        // recorded launch vector with structured pieces removed.
        let previous = match (&record.args_override, &profile_argv, &record.user_args) {
            (Some(existing), _, _) => existing.clone(),
            (None, Some(argv), _) => argv.clone(),
            (None, None, Some(user)) => user.clone(),
            (None, None, None) => {
                let mut stripped = record.arguments.clone();
                let _ = Self::extract_effort(&record.harness, &mut stripped);
                stripped = remove_launch_arg(&stripped, "--model").unwrap_or(stripped);
                stripped
            }
        };
        let next = match change {
            LaunchArgsChange::Replace(argv) => argv.clone(),
            LaunchArgsChange::Add(arg) => {
                if arg.is_empty() {
                    return Err(fail(
                        "an added launch argument must not be empty".to_owned(),
                    ));
                }
                let mut next = base.clone();
                next.push(arg.clone());
                next
            }
            LaunchArgsChange::Remove(flag) => remove_launch_arg(&base, flag)?,
            LaunchArgsChange::Clear => unreachable!("clear returns above"),
        };
        if next.iter().any(|arg| arg.is_empty()) {
            return Err(fail(
                "launch arguments must not contain an empty argument".to_owned(),
            ));
        }
        // No value-less value-taking flag may survive a removal.
        for (index, item) in next.iter().enumerate() {
            if VALUE_TAKING_FLAGS.contains(&item.as_str())
                && !MULTI_VALUE_FLAGS.contains(&item.as_str())
                && next
                    .get(index + 1)
                    .is_none_or(|value| value.starts_with('-'))
            {
                return Err(fail(format!(
                    "launch argument {item:?} would be left without its value; rewrite the launch arguments with --args instead"
                )));
            }
        }
        // A no-MCP or lean profile must not gain an MCP config here
        // (MUST3): Claude merges repeated --mcp-config at launch.
        if let Some(profile) = self.profile_for_record(&record) {
            let touches_mcp = |argv: &[String]| {
                argv.iter().any(|item| {
                    item == "--mcp-config"
                        || item == "--strict-mcp-config"
                        || item.starts_with("--mcp-config=")
                })
            };
            if (profile.no_mcp_servers || profile.coordinator_lean.is_some())
                && touches_mcp(&next)
                && !touches_mcp(&previous)
            {
                return Err(fail(format!(
                    "profile {profile_name:?} declares no_mcp_servers or coordinator_lean; its MCP configuration cannot be changed with set",
                    profile_name = record.profile.as_deref().unwrap_or_default()
                )));
            }
        }
        // A base that itself carries an unpinned --mcp-config (the profile
        // adds MCP servers) refuses every change that leaves it unpinned;
        // say where it comes from instead of blaming the change (round 11).
        let unpinned_mcp = |argv: &[String]| {
            argv.iter()
                .any(|item| item == "--mcp-config" || item.starts_with("--mcp-config="))
                && !argv.iter().any(|item| {
                    item == "--strict-mcp-config" || item.starts_with("--strict-mcp-config=")
                })
        };
        if unpinned_mcp(&previous) && unpinned_mcp(&next) {
            let source = match (&record.args_override, record.profile.as_deref()) {
                (None, Some(profile_name)) if profile_argv.is_some() => {
                    format!("launch profile {profile_name:?} (.agentctl/profiles.json) passes")
                }
                _ => format!("agent {agent_name:?}'s recorded launch arguments pass"),
            };
            return Err(fail(format!(
                "{source} --mcp-config without --strict-mcp-config, which adds MCP servers; set refuses to change such launch arguments unless the change adds --strict-mcp-config; pin the profile with strict_mcp_config or remove its --mcp-config"
            )));
        }
        // Allow-list (#2558 policy): only the strict-MCP pin and the
        // harness's effort form may change here; everything else is the
        // launch profile's business.
        crate::profiles::check_set_allow_list(&record.harness, &previous, &next)?;
        let mut next = next;
        let previous_reasoning_effort = record.reasoning_effort.clone();
        // An allowed effort change is structured: it moves into the
        // record's reasoning_effort, never the base vector.
        if let Some(level) = Self::extract_effort(&record.harness, &mut next)? {
            record.reasoning_effort = Some(level);
        }
        // As set-effort does: a recorded switch supersedes an observed
        // fallback until the next launch reports one again.
        if record.reasoning_effort != previous_reasoning_effort {
            record.effective_reasoning_effort = None;
        }
        // Refuse a vector the next relaunch would refuse (#1822 checks),
        // with the effective effort (the record's, else the profile's).
        let effective_effort = record.reasoning_effort.is_some()
            || profile_argv.is_some() && record.profile.is_some() && {
                let root = self.configuration_root_for_record(&record, false)?;
                let (_, profiles) = crate::profiles::load_profiles(&root, true)?;
                record
                    .profile
                    .as_deref()
                    .and_then(|name| profiles.get(name))
                    .is_some_and(|profile| profile.reasoning_effort.is_some())
            };
        crate::profiles::validate_structured_harness_argument_conflicts(
            "set launch arguments",
            &record.harness,
            &next,
            record.model.is_some(),
            effective_effort,
            true,
        )?;
        // Exactly start's validation (MUST1): the bypass rule for every
        // record, and the headless adapter's argument check for headless.
        crate::profiles::require_permission_bypass(
            &format!("agent {agent_name:?} launch"),
            &record.harness,
            &next,
        )?;
        // The record vector and the spec tail are the composed next
        // launch (structured effort/model applied), so spec/policy
        // replays launch exactly this; the override keeps only the base.
        let composed = self.composed_launch(&record, &next)?;
        if record.is_headless() {
            let adapter =
                crate::headless::adapter::adapter_for(&record.harness).ok_or_else(|| {
                    fail(format!(
                        "no headless adapter for harness {:?}",
                        record.harness
                    ))
                })?;
            adapter.validate_arguments(&composed).map_err(fail)?;
            if record.harness == "claude" {
                crate::profiles::require_permission_bypass(
                    &format!("agent {agent_name:?} launch"),
                    &record.harness,
                    &composed,
                )?;
            }
        }
        // Store the rendered vector (MUST2): MCP, strict and safety
        // arguments, so relaunch paths that replay record.arguments keep
        // them. Lean is NOT rendered here (round-12 MUST): it writes the
        // live lane's settings file and names this command's executable
        // in its hook; every real relaunch renders lean itself
        // (finish_launch_plan, restart_with_resume, the headless launch).
        let composed = self.render_relaunch_arguments(&record, composed, false)?;
        record.arguments = composed.clone();
        // Who changed what (#2558 policy): caller, UTC time, old -> new.
        // The effort a later clear restores: carried along an existing
        // override chain while the lane's effort is still what the
        // chain's last set recorded; otherwise (a new override, or a
        // set-effort since the last set) the effort before this change.
        let effort_before_override =
            carried_effort_origin.unwrap_or_else(|| previous_reasoning_effort.clone());
        record.args_override = Some(next.clone());
        record.args_change = Some(json!({
            "change": CHANGE_SET,
            "by": std::env::var("AGENTCTL_AGENT").unwrap_or_else(|_| "cli".to_owned()),
            "at": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_secs_f64()),
            "previous": previous,
            "arguments": next,
            "previous_reasoning_effort": previous_reasoning_effort,
            "reasoning_effort": record.reasoning_effort,
            "effort_before_override": effort_before_override,
        }));
        rewrite_spec_tail(&mut record, &composed);
        // An override present: stamp the spec so older binaries refuse
        // the record instead of silently launching the profile's args.
        if let Some(spec) = record
            .launch_spec
            .as_mut()
            .and_then(|spec| spec.as_object_mut())
        {
            spec.insert(
                "schema".to_owned(),
                Value::String(super::launch_spec::SCHEMA_SET.to_owned()),
            );
        }
        self.save(&record)?;
        // Effort changes are intentional and visible (owner rule 319).
        let mut result = super::launch_spec::redact_document(&json!({
            "name": record.name,
            "arguments": next,
            "previous": previous,
            "previous_effort": previous_reasoning_effort,
            "declared_effort": record.reasoning_effort,
        }));
        // Allowed on the designated coordinator (checked before any write):
        // say what an older build now misses.
        if designated {
            result["warning"] = json!(format!(
                "agent {agent_name:?} is the designated coordinator: an agentctl build without launch-argument overrides skips this record now, so its coordinator and caller lookups no longer find it; clear it with `agentctl set {agent_name} --clear-args` if one still reads this registry"
            ));
        }
        Ok(result)
    }

    /// The control tree: the designated coordinator at the root, every agent under its nearest
    /// `managed_by` that is registered here, and the rest under the root. Roots and each node's
    /// children order by the shared ordering key (#2950 agentctl-tab-ordering-policy), so
    /// coordinators among siblings come first by transitive report count.
    pub fn tree(&self) -> Result<Value> {
        self.clean_departures()?;
        let records = self.readable_records()?;
        let designation = self.designated_record(&records)?;
        let designated = designation
            .as_ref()
            .and_then(|(_, record)| record.as_ref().map(|record| record.name.clone()));
        Ok(self.tree_document(
            &records,
            designation.as_ref().map(|(designation, _)| designation),
            designated.as_deref(),
        ))
    }

    /// The designation `org move` plans to write for `record`, for
    /// the after tree alone: name and token are what a tree shows,
    /// and the real write stamps its own time and caller.
    pub(super) fn planned_designation(&self, record: &AgentRecord) -> Designation {
        Designation {
            unknown: Default::default(),
            schema: DESIGNATION_SCHEMA.to_owned(),
            name: record.name.clone(),
            token: record.token.clone(),
            set_at: 0.0,
            set_by: None,
        }
    }

    /// [`Self::tree`]'s document over records and a designation
    /// already read, so `org move` prints its before and after trees
    /// in exactly `tree --json`'s shape (#3135). The after records
    /// carry the proposed edges, which is what makes ordering,
    /// notes, pinned sources, and team-speaker currency the proposed
    /// ones rather than a re-rendering of the old facts. Reads only:
    /// ordering facts, the restore list, and nothing else.
    pub(super) fn tree_document(
        &self,
        records: &[AgentRecord],
        designation: Option<&Designation>,
        designated: Option<&str>,
    ) -> Value {
        let departures = super::coordination::read_departures(&self.registry);
        self.tree_document_at(
            records,
            designation,
            designated,
            &departures,
            unix_seconds(),
        )
    }

    /// [`Self::tree_document`] at a snapshot's own departures and
    /// time. An org plan judged parking expiry and departure at
    /// that instant, so its before and after trees must not rebuild
    /// nodes from a fresh read that could disagree with the plan.
    pub(super) fn tree_document_at(
        &self,
        records: &[AgentRecord],
        designation: Option<&Designation>,
        designated: Option<&str>,
        departures: &Departures,
        now: f64,
    ) -> Value {
        let designated = designated.map(str::to_owned);
        let nodes = control_nodes_at(records, departures, now);
        let registry = self.registry_text();
        let boot = agent_queue::identity::current_boot_id().ok();
        let effective = effective_tree(&nodes, Path::new(&registry), designated.as_deref());
        let (parents, notes) = (effective.parents.clone(), effective.notes.clone());
        // Recorded edges stay visible as annotations rather than as
        // the shape: a lane names what it rolled up from, and a
        // nominal manager says how many recorded reports it doesn't hold.
        let annotations: BTreeMap<String, Value> = nodes.iter().map(|node| {
            let recorded: Vec<String> = nodes.iter()
                .filter(|n| effective.raw.get(&n.name).cloned().flatten().as_deref() == Some(node.name.as_str()))
                .map(|n| n.name.clone()).collect();
            let held: Vec<&String> = recorded.iter()
                .filter(|n| effective.parent(n) == Some(node.name.as_str())).collect();
            (node.name.clone(), json!({
                "departing": node.departing,
                "counting": effective.counts(&node.name),
                "effective_parent": effective.parent(&node.name),
                "recorded_parent": effective.raw.get(&node.name).cloned().flatten(),
                "recorded_authority": effective.recorded_authority.get(&node.name).copied().flatten(),
                "authority": effective.authority.get(&node.name).copied().flatten(),
                "manager_role": node.manager_role.as_ref().map(|r| json!({
                    "state": r.state, "grant_id": r.grant_id,
                    "current": current_grant(&nodes, Path::new(&registry), node).is_some()
                        && node.holds_nothing(designated.as_deref()).is_none(),
                    "root": r.root.as_ref().map(|root| root.name.clone()),
                })),
                "creation_only": Some(node.name.as_str()) != designated.as_deref()
                    && current_grant(&nodes, Path::new(&registry), node).is_none()
                    && nodes.iter().any(|n| effective.raw.get(&n.name).cloned().flatten().as_deref() == Some(node.name.as_str())
                        && effective.recorded_authority.get(&n.name).copied().flatten() == Some("creation")),
                "parked": node.parked.as_ref().map(|p| json!({
                    "reason": p.reason, "parked_at": p.parked_at, "review_at": p.review_at,
                    "overdue": node.park_overdue(),
                })),
                "finished": node.finished.as_ref().map(|f| json!({
                    "kind": f.kind, "since": f.since, "verdict": f.verdict,
                })),
                "unowned": node.unowned.is_some(),
                "standing": node.standing,
                "holds_nothing": node.holds_nothing(designated.as_deref()),
                "recorded_reports": recorded,
                "recorded_reports_not_held": recorded.len() - held.len(),
            }))
        }).collect();
        let restore_agents = restore_agent_names(&self.registry);
        let facts = self.ordering_facts_at(records, designated.clone(), &nodes);
        // The resolved speaker row per agent (#3135), judged against
        // these records and this root, so a stale grant shows as
        // stale in the tree that made it stale.
        let designated_record = designated
            .as_deref()
            .and_then(|name| records.iter().find(|record| record.name == name));
        let speakers: BTreeMap<String, Value> = records
            .iter()
            .filter_map(|record| {
                super::org::team_speaker_row(
                    record,
                    records,
                    designated_record,
                    designation.is_some(),
                    &registry,
                )
                .map(|row| (record.name.clone(), row))
            })
            .collect();
        let counts = facts.counts();
        #[allow(clippy::too_many_arguments)]
        fn build(
            name: &str,
            records: &[AgentRecord],
            parents: &BTreeMap<String, Option<String>>,
            notes: &BTreeMap<String, &'static str>,
            designated: Option<&str>,
            boot: Option<&str>,
            restore_agents: &BTreeSet<String>,
            facts: &crate::tab_order::OrderFacts,
            counts: &BTreeMap<String, crate::tab_order::ReportCounts>,
            speakers: &BTreeMap<String, Value>,
            annotations: &BTreeMap<String, Value>,
        ) -> Value {
            let record = records.iter().find(|record| record.name == name);
            let mut child_names: Vec<String> = parents
                .iter()
                .filter(|(_, parent)| parent.as_deref() == Some(name))
                .map(|(child, _)| child.clone())
                .collect();
            child_names.sort_by(|left, right| {
                facts
                    .key_for(left, counts)
                    .cmp(&facts.key_for(right, counts))
            });
            let children: Vec<Value> = child_names
                .iter()
                .map(|child| {
                    build(
                        child,
                        records,
                        parents,
                        notes,
                        designated,
                        boot,
                        restore_agents,
                        facts,
                        counts,
                        speakers,
                        annotations,
                    )
                })
                .collect();
            let (pinned, pinned_source) = record.map_or((false, "none"), |record| {
                pinned_classification(record, designated, restore_agents, !children.is_empty())
            });
            json!({
                "name": name,
                "token": record.map(|record| record.token.clone()),
                "lifecycle": record.map(|record| record.lifecycle.clone()),
                "harness": record.map(|record| record.harness.clone()),
                "coordinator": Some(name) == designated,
                "control": if Some(name) == designated { "designated-coordinator" } else { notes.get(name).copied().unwrap_or("unmanaged") },
                "created_by": record.and_then(|record| record.edge(CREATED_BY)),
                "managed_by": record.and_then(|record| record.edge(MANAGED_BY)),
                "harness_pid": record.and_then(|record| record.current_harness_pid(boot)),
                "pinned": pinned,
                "pinned_source": pinned_source,
                // The grant with its currency, or null (#3135): a
                // stale grant stays visible, with the reason it
                // speaks for nobody now.
                "team_speaker": speakers.get(name),
                "coordination": annotations.get(name),
                "children": children,
            })
        }
        let mut root_names: Vec<String> = parents
            .iter()
            .filter(|(_, parent)| parent.is_none())
            .map(|(name, _)| name.clone())
            .collect();
        root_names.sort_by(|left, right| {
            facts
                .key_for(left, &counts)
                .cmp(&facts.key_for(right, &counts))
        });
        let roots: Vec<Value> = root_names
            .iter()
            .map(|name| {
                build(
                    name,
                    records,
                    &parents,
                    &notes,
                    designated.as_deref(),
                    boot.as_deref(),
                    &restore_agents,
                    &facts,
                    &counts,
                    &speakers,
                    &annotations,
                )
            })
            .collect();
        json!({
            "registry": registry,
            "coordinator": designated,
            // Display only (#2987 owner-principal-marker): not a record, an
            // edge, or a designation change.
            "owner_principal": designated.as_ref().map(|_| "owner"),
            "designation": designation.map(|designation| json!({
                "name": designation.name,
                "token": designation.token,
                "resolved": designated.is_some(),
            })),
            "agents": records.len(),
            "unchecked_bridges": facts.unchecked_bridges,
            "roots": roots,
        })
    }
}

/// Render [`ManagedAgents::tree`] as indented text, one agent per line.
pub fn render_tree(tree: &Value) -> String {
    fn line(node: &Value, prefix: &str, last: bool, top: bool, out: &mut String) {
        let mut facts = vec![node["lifecycle"].as_str().unwrap_or("unknown").to_owned()];
        if node["coordinator"] == true {
            facts.insert(0, "designated coordinator".to_owned());
        }
        if node["pinned"] == true {
            facts.push("pinned".to_owned());
        }
        // A current speaker speaks for the team; a stale grant is
        // named as stale, never as authority it no longer holds.
        if node["team_speaker"]["current"] == true {
            facts.push("team speaker".to_owned());
        } else if node["team_speaker"].is_object() {
            facts.push(format!(
                "stale team-speaker grant ({})",
                node["team_speaker"]["reason"]
                    .as_str()
                    .unwrap_or("not current")
            ));
        }
        match node["control"].as_str() {
            Some("unmanaged") if !top => facts.push("no manager recorded".to_owned()),
            Some("manager-not-here") => facts.push(format!(
                "managed by {} outside this registry or stopped",
                node["managed_by"]["agent"].as_str().unwrap_or("?")
            )),
            Some("cycle") => facts.push("managed_by forms a cycle; cut here".to_owned()),
            Some("unclassified") => facts.push(format!(
                "unclassified edge to {}; rolled up here",
                node["coordination"]["recorded_parent"]
                    .as_str()
                    .unwrap_or("?")
            )),
            Some("parked") => facts.push(format!(
                "parked until review ({})",
                node["coordination"]["parked"]["reason"]
                    .as_str()
                    .unwrap_or("no reason")
            )),
            Some("parked-overdue") => facts.push(format!(
                "parked, review overdue ({})",
                node["coordination"]["parked"]["reason"]
                    .as_str()
                    .unwrap_or("no reason")
            )),
            Some("unowned") => {
                facts.push("deliberately unowned; counts at the coordinator".to_owned())
            }
            _ => {}
        }
        let coordination = &node["coordination"];
        if coordination["departing"] == true {
            facts.push("departing".to_owned());
        }
        if let Some(kind) = coordination["finished"]["kind"].as_str() {
            facts.push(format!("finished ({kind})"));
        }
        match coordination["manager_role"]["state"].as_str() {
            Some("granted") if coordination["manager_role"]["current"] == true => {
                facts.push("granted manager".to_owned())
            }
            Some(state @ ("declined" | "revoked")) => facts.push(format!("manager role {state}")),
            Some(_) => facts.push("manager grant not current".to_owned()),
            None if coordination["creation_only"] == true => {
                facts.push("creation-only manager".to_owned())
            }
            None => {}
        }
        if let Some(not_held) = coordination["recorded_reports_not_held"]
            .as_u64()
            .filter(|n| *n > 0)
        {
            facts.push(format!("{not_held} recorded report(s) it doesn't hold"));
        }
        let created = node["created_by"]["agent"].as_str();
        let managed = node["managed_by"]["agent"].as_str();
        if let Some(creator) = created.filter(|creator| Some(*creator) != managed) {
            facts.push(format!("created by {creator}"));
        }
        let branch = if top {
            ""
        } else if last {
            "└── "
        } else {
            "├── "
        };
        out.push_str(&format!(
            "{prefix}{branch}{} ({})\n",
            node["name"].as_str().unwrap_or("?"),
            facts.join("; ")
        ));
        let children = node["children"].as_array().cloned().unwrap_or_default();
        let next = if top {
            prefix.to_owned()
        } else if last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}│   ")
        };
        for (index, child) in children.iter().enumerate() {
            line(child, &next, index + 1 == children.len(), false, out);
        }
    }
    let mut out = String::new();
    if tree["coordinator"].is_null() {
        out.push_str("(no coordinator designated; run `agentctl coordinator set NAME`)\n");
    } else {
        out.push_str("owner (principal)\n");
    }
    for root in tree["roots"].as_array().into_iter().flatten() {
        line(root, "", true, true, &mut out);
    }
    if tree["roots"].as_array().is_none_or(Vec::is_empty) {
        out.push_str("(no agents registered)\n");
    }
    for bridge in tree["unchecked_bridges"].as_array().into_iter().flatten() {
        if let Some(bridge) = bridge.as_str() {
            out.push_str(&format!("unchecked bridge: {bridge}\n"));
        }
    }
    out
}

/// The conversation selector (`--session-id`/`--resume` plus its value)
/// a launch-spec tail carries, so a rewritten tail keeps the recorded
/// conversation (#2558).
fn spec_selector(spec: &Value) -> Vec<String> {
    let Some(items) = spec["argv"].as_array() else {
        return Vec::new();
    };
    let tail: Vec<String> = items
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect();
    for pair in tail.windows(2) {
        if pair[0] == "--session-id" || pair[0] == "--resume" {
            return pair.to_vec();
        }
    }
    Vec::new()
}

/// `args_change.change` of an entry `agentctl set` logged by changing
/// the override (#2558).
const CHANGE_SET: &str = "set";
/// `args_change.change` of an entry logged by `--clear-args`.
const CHANGE_CLEAR: &str = "clear";
/// `args_change` key set-effort adds (#2558 round 13): the operator chose
/// a level after the last set, so a clear keeps it.
pub(super) const EFFORT_SET_SINCE: &str = "effort_set_since";

/// The effort a clear of `record`'s override restores (#2558 round-12
/// MUST), or `None` to leave the effort alone. Only an entry logged by a
/// SET is a source, and only while no set-effort ran since it and the
/// record's effort still equals the level that set recorded: a clear's own
/// entry never is, and a level chosen since is kept. The inner `None` is
/// "no effort".
fn effort_a_clear_restores(record: &AgentRecord) -> Option<Option<String>> {
    record.args_override.as_ref()?;
    let last = record.args_change.as_ref()?;
    if last.get("change") != Some(&json!(CHANGE_SET))
        || last.get(EFFORT_SET_SINCE) == Some(&json!(true))
    {
        return None;
    }
    if *last.get("reasoning_effort")? != json!(record.reasoning_effort) {
        return None;
    }
    match last.get("effort_before_override")? {
        Value::Null => Some(None),
        Value::String(level) => Some(Some(level.clone())),
        _ => None,
    }
}

/// Rewrite a launch spec's tail to `program + selector + composed`,
/// keeping what ran launchable by the spec replay (#2558).
fn rewrite_spec_tail(record: &mut AgentRecord, composed: &[String]) {
    let Some(spec) = record
        .launch_spec
        .as_mut()
        .and_then(|spec| spec.as_object_mut())
    else {
        return;
    };
    let current = spec.get("argv").cloned().unwrap_or(Value::Null);
    let selector = spec_selector(&current);
    let mut argv = Vec::with_capacity(composed.len() + 3);
    // A program element only when the first element is not a flag: some
    // specs hold just the argument tail (selector first).
    if let Some(program) = current
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item.as_str())
        .filter(|first| !first.starts_with('-'))
    {
        argv.push(Value::String(program.to_owned()));
    }
    argv.extend(selector.iter().cloned().map(Value::String));
    argv.extend(
        composed
            .iter()
            .filter(|item| !selector.contains(item))
            .cloned()
            .map(Value::String),
    );
    spec.insert("argv".to_owned(), Value::Array(argv));
}

/// One launch-argument change requested by `agentctl set` (#2558).
#[derive(Clone, Debug, PartialEq)]
pub enum LaunchArgsChange {
    /// Replace the whole argument vector.
    Replace(Vec<String>),
    /// Append one argument.
    Add(String),
    /// Remove one flag (and its value, for a value-taking flag).
    Remove(String),
    /// Clear the override, back to the launch profile's arguments.
    Clear,
}

/// Flags that take the following token as their value; removing one
/// removes the value with it so no orphan is left (#2558).
const VALUE_TAKING_FLAGS: [&str; 8] = [
    "--mcp-config",
    "--model",
    "--settings",
    "--resume",
    "--session-id",
    "--add-dir",
    "--permission-mode",
    "--effort",
];

/// Flags whose value is every following non-flag token (`--mcp-config`
/// and `--add-dir` accept several files): removing one removes them all.
const MULTI_VALUE_FLAGS: [&str; 2] = ["--mcp-config", "--add-dir"];

pub(crate) fn remove_launch_arg(argv: &[String], flag: &str) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(argv.len());
    let mut items = argv.iter().peekable();
    let mut removed = false;
    while let Some(item) = items.next() {
        if item == flag {
            removed = true;
            if MULTI_VALUE_FLAGS.contains(&flag) {
                // Every following non-flag token is a value of this flag.
                while items.peek().is_some_and(|next| !next.starts_with('-')) {
                    items.next();
                }
            } else if VALUE_TAKING_FLAGS.contains(&flag) {
                if items.peek().is_some_and(|next| !next.starts_with('-')) {
                    items.next();
                }
            } else if items.peek().is_some_and(|next| !next.starts_with('-')) {
                return Err(fail(format!(
                    "removing {flag:?} would orphan the value after it; rewrite the launch arguments with --args instead"
                )));
            }
            continue;
        }
        if item.starts_with(&format!("{flag}=")) {
            removed = true;
            continue;
        }
        out.push(item.clone());
    }
    if !removed {
        return Err(fail(format!("launch arguments do not contain {flag:?}")));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn edge(agent: &str, token: &str) -> Option<Edge> {
        Some(Edge {
            unknown: Default::default(),
            agent: agent.to_owned(),
            registry: "/r".to_owned(),
            token: token.to_owned(),
            proof: PROOF_ANCESTRY.to_owned(),
        })
    }

    fn node(name: &str, managed_by: Option<Edge>, reachable: bool) -> ControlNode {
        ControlNode {
            name: name.to_owned(),
            token: format!("t-{name}"),
            former_tokens: Vec::new(),
            created_by: managed_by.clone(),
            managed_by,
            managed_by_malformed: false,
            lifecycle: "running".to_owned(),
            manager_role: None,
            parked: None,
            unowned: None,
            finished: None,
            departing: false,
            standing: false,
            now: 1_000_000.0,
            reachable,
        }
    }

    #[test]
    fn a_notice_goes_to_the_nearest_reachable_manager_then_the_coordinator() {
        let registry = Path::new("/r");
        let mut nodes = vec![
            node("coord", None, true),
            node("lieutenant", edge("coord", "t-coord"), true),
            node("worker", edge("lieutenant", "t-lieutenant"), true),
            node("deep", edge("worker", "t-worker"), true),
            node("orphan", None, true),
            node("stale", edge("lieutenant", "t-gone"), true),
            node(
                "foreign",
                Some(Edge {
                    registry: "/other".to_owned(),
                    ..edge("lieutenant", "t-lieutenant").unwrap()
                }),
                true,
            ),
        ];
        let to = |nodes: &[ControlNode], agent: &str| {
            controller_of(nodes, registry, Some("coord"), agent)
        };
        assert_eq!(to(&nodes, "worker").as_deref(), Some("lieutenant"));
        assert_eq!(to(&nodes, "deep").as_deref(), Some("worker"));
        assert_eq!(to(&nodes, "lieutenant").as_deref(), Some("coord"));
        assert_eq!(to(&nodes, "orphan").as_deref(), Some("coord"));
        assert_eq!(to(&nodes, "stale").as_deref(), Some("coord"));
        assert_eq!(to(&nodes, "foreign").as_deref(), Some("coord"));
        assert_eq!(
            to(&nodes, "coord"),
            None,
            "the coordinator is never told about itself"
        );
        // A dead lieutenant passes its workers' notices up to its own manager.
        nodes[1].reachable = false;
        assert_eq!(to(&nodes, "worker").as_deref(), Some("coord"));
        assert_eq!(to(&nodes, "deep").as_deref(), Some("worker"));
        // A revived manager keeps its workers through its former tokens.
        nodes[1].reachable = true;
        nodes[1].token = "t-lieutenant-2".to_owned();
        nodes[1].former_tokens = vec!["t-lieutenant".to_owned()];
        assert_eq!(to(&nodes, "worker").as_deref(), Some("lieutenant"));
        // A cycle ends at the designated coordinator.
        nodes[0].managed_by = edge("deep", "t-deep");
        assert_eq!(to(&nodes, "lieutenant").as_deref(), Some("coord"));
        let undesignated = controller_of(&nodes, registry, None, "orphan");
        assert_eq!(undesignated, None);
    }

    #[test]
    fn purpose_validation_and_brief_lines() {
        assert_eq!(
            validated_purpose("  fix the parser  ").unwrap(),
            "fix the parser"
        );
        assert!(validated_purpose("").is_err());
        assert!(validated_purpose("two\nlines").is_err());
        assert!(validated_purpose(&"x".repeat(PURPOSE_MAX_CHARS + 1)).is_err());
        assert_eq!(
            purpose_from_brief("\n# Fix the parser\n\nDetails follow.").as_deref(),
            Some("Fix the parser")
        );
        assert_eq!(
            purpose_from_brief("- [from coord via agentctl] queued\n- Review the diff\n")
                .as_deref(),
            Some("Review the diff")
        );
        assert_eq!(purpose_from_brief("  \n```\n"), None);
        let long = format!("word {}", "x".repeat(PURPOSE_MAX_CHARS));
        assert_eq!(
            purpose_from_brief(&long).map(|line| line.chars().count()),
            Some(PURPOSE_MAX_CHARS)
        );
    }

    #[test]
    fn purpose_sources_resolve_in_order() {
        assert_eq!(
            resolve_purpose(Some("explicit"), Some("slot"), Some("brief line")).as_deref(),
            Some("explicit")
        );
        assert_eq!(
            resolve_purpose(None, Some("slot purpose"), Some("brief line")).as_deref(),
            Some("slot purpose")
        );
        assert_eq!(
            resolve_purpose(None, Some("  "), Some("brief line")).as_deref(),
            Some("brief line")
        );
        assert_eq!(resolve_purpose(None, None, Some("  \n")), None);
        assert_eq!(resolve_purpose(None, None, None), None);
    }

    #[test]
    fn revive_order_puts_managers_before_their_workers() {
        let registry = Path::new("/r");
        let nodes = vec![
            node("coord", None, true),
            node("a-worker", edge("lieutenant", "t-lieutenant"), true),
            node("lieutenant", edge("coord", "t-coord"), true),
            node("b-unmanaged", None, true),
            node("z-deep", edge("a-worker", "t-a-worker"), true),
        ];
        let names: Vec<String> = ["a-worker", "b-unmanaged", "coord", "lieutenant", "z-deep"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        assert_eq!(
            tree_order(&nodes, registry, Some("coord"), &names),
            ["coord", "b-unmanaged", "lieutenant", "a-worker", "z-deep"]
        );
    }

    static INDEX_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// A scratch host index and the registries its entries name. Unit tests
    /// call only the directory-taking prune, never the real default.
    struct IndexScratch {
        root: PathBuf,
    }

    impl IndexScratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agentctl-coordinator-index-{label}-{}-{}",
                std::process::id(),
                INDEX_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("index")).unwrap();
            Self { root }
        }

        fn index(&self) -> PathBuf {
            self.root.join("index")
        }

        fn registry(&self, name: &str) -> String {
            self.root.join(name).display().to_string()
        }

        /// One index entry as `coordinator set` writes it, plus a field a
        /// later v1 writer might add.
        fn write(&self, path: &Path, schema: &str, registry: &str, token: &str) {
            let entry = json!({
                "schema": schema,
                "registry": registry,
                "name": "coordinator",
                "token": token,
                "future_field": true,
            });
            fs::write(path, entry.to_string()).unwrap();
        }

        /// A proved v1 entry for `registry`, under its hash name.
        fn entry(&self, registry: &str) -> PathBuf {
            let path = host_index_path(&self.index(), registry);
            self.write(&path, HOST_INDEX_SCHEMA, registry, "fixture-token");
            path
        }
    }

    impl Drop for IndexScratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn index_snapshot(directory: &Path) -> BTreeMap<String, Vec<u8>> {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap_or_default(),
                )
            })
            .collect()
    }

    fn assert_index_kept(report: &Value, path: &Path, reason: &str, registry: Option<&str>) {
        let path = path.display().to_string();
        let row = report["kept"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["path"].as_str() == Some(path.as_str()))
            .unwrap_or_else(|| panic!("no kept row for {path}: {report}"));
        assert_eq!(row["reason"].as_str(), Some(reason), "{row}");
        assert_eq!(
            row.get("registry").and_then(Value::as_str),
            registry,
            "{row}"
        );
    }

    fn index_row_paths(rows: &Value) -> Vec<String> {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn coordinator_prune_index_deletes_only_a_proved_entry_whose_registry_is_gone() {
        let scratch = IndexScratch::new("table");
        let index = scratch.index();
        // The one candidate: proved, its registry never created.
        let gone = scratch.registry("gone");
        let gone_path = host_index_path(&index, &gone);
        scratch.write(&gone_path, HOST_INDEX_SCHEMA, &gone, "SENTINEL-TOKEN-724");
        // Registries that exist: designated, designation gone, and a link
        // to a directory.
        let live = scratch.registry("live");
        fs::create_dir(&live).unwrap();
        fs::write(Path::new(&live).join("coordinator.json"), "{}").unwrap();
        let live_path = scratch.entry(&live);
        let undesignated = scratch.registry("undesignated");
        fs::create_dir(&undesignated).unwrap();
        let undesignated_path = scratch.entry(&undesignated);
        let linked = scratch.registry("linked");
        std::os::unix::fs::symlink(&live, &linked).unwrap();
        let linked_path = scratch.entry(&linked);
        // Registries neither proved gone nor directories: a file, a broken
        // link, and a path under a file.
        let file = scratch.registry("registry-file");
        fs::write(&file, "not a directory").unwrap();
        let file_path = scratch.entry(&file);
        let broken = scratch.registry("broken");
        std::os::unix::fs::symlink(scratch.root.join("no-target"), &broken).unwrap();
        let broken_path = scratch.entry(&broken);
        let under_file = format!("{file}/child");
        let under_file_path = scratch.entry(&under_file);
        // Entries that prove nothing: malformed, a future schema, a wrong
        // hash name, a relative registry, a link, and a directory.
        let malformed_path = index.join("malformed.json");
        fs::write(&malformed_path, "{").unwrap();
        let future = scratch.registry("future-gone");
        let future_path = host_index_path(&index, &future);
        scratch.write(
            &future_path,
            "agentctl-coordinator-index/v2",
            &future,
            "fixture-token",
        );
        let mismatched = scratch.registry("mismatched-gone");
        let mismatched_path = index.join("not-the-hash.json");
        scratch.write(
            &mismatched_path,
            HOST_INDEX_SCHEMA,
            &mismatched,
            "fixture-token",
        );
        let relative_path = host_index_path(&index, "relative/registry");
        scratch.write(
            &relative_path,
            HOST_INDEX_SCHEMA,
            "relative/registry",
            "fixture-token",
        );
        let symlinked = scratch.registry("symlinked-gone");
        let symlinked_path = host_index_path(&index, &symlinked);
        let target = scratch.root.join("symlink-target.json");
        scratch.write(&target, HOST_INDEX_SCHEMA, &symlinked, "fixture-token");
        std::os::unix::fs::symlink(&target, &symlinked_path).unwrap();
        let directory_path = index.join("directory.json");
        fs::create_dir(&directory_path).unwrap();
        // Names that are not entries at all.
        let temporary = index.join(".message.1.0");
        fs::write(&temporary, "{}").unwrap();
        let uppercase = index.join("upper.JSON");
        fs::write(&uppercase, "{}").unwrap();
        let before = index_snapshot(&index);

        let preview = prune_host_index_in(&index, false).unwrap();
        assert_eq!(preview["schema"], json!(HOST_INDEX_PRUNE_SCHEMA));
        assert_eq!(preview["index"], json!(index.display().to_string()));
        assert_eq!(preview["apply"], json!(false));
        assert_eq!(
            preview["would_remove"],
            json!([{"path": gone_path.display().to_string(), "registry": gone}])
        );
        assert!(preview.get("removed").is_none(), "{preview}");
        assert_eq!(preview["failed"], json!([]));
        assert_eq!(
            preview["ignored"],
            json!([
                temporary.display().to_string(),
                uppercase.display().to_string()
            ])
        );
        assert_eq!(preview["kept"].as_array().unwrap().len(), 12, "{preview}");
        for (path, registry) in [
            (&live_path, &live),
            (&undesignated_path, &undesignated),
            (&linked_path, &linked),
        ] {
            assert_index_kept(&preview, path, "registry-exists", Some(registry));
        }
        for (path, registry) in [
            (&file_path, &file),
            (&broken_path, &broken),
            (&under_file_path, &under_file),
        ] {
            assert_index_kept(&preview, path, "unproved-registry", Some(registry));
        }
        for path in [
            &malformed_path,
            &future_path,
            &mismatched_path,
            &relative_path,
            &symlinked_path,
            &directory_path,
        ] {
            assert_index_kept(&preview, path, "unproved-entry", None);
        }
        let rendered = preview.to_string();
        assert!(!rendered.contains("SENTINEL-TOKEN-724"), "{rendered}");
        assert!(!rendered.contains("fixture-token"), "{rendered}");
        assert!(!rendered.contains(&future), "{rendered}");
        assert_eq!(index_snapshot(&index), before, "a preview changes nothing");

        let applied = prune_host_index_in(&index, true).unwrap();
        assert_eq!(applied["apply"], json!(true));
        assert_eq!(
            applied["removed"],
            json!([{"path": gone_path.display().to_string(), "registry": gone}])
        );
        assert!(applied.get("would_remove").is_none(), "{applied}");
        assert_eq!(applied["failed"], json!([]));
        assert_eq!(applied["kept"], preview["kept"]);
        assert_eq!(applied["ignored"], preview["ignored"]);
        let mut after = before;
        after.remove(gone_path.file_name().unwrap().to_str().unwrap());
        assert_eq!(index_snapshot(&index), after, "only the gone entry went");

        let again = prune_host_index_in(&index, true).unwrap();
        assert_eq!(again["removed"], json!([]));
        assert_eq!(again["failed"], json!([]));
        assert_eq!(again["kept"], preview["kept"]);
        assert_eq!(index_snapshot(&index), after, "a rerun removes nothing");
    }

    #[test]
    fn coordinator_prune_index_reproves_each_candidate_before_deleting_it() {
        let scratch = IndexScratch::new("race");
        let index = scratch.index();
        let recreated = scratch.registry("recreated");
        let recreated_path = scratch.entry(&recreated);
        let rewritten = scratch.registry("rewritten");
        let rewritten_path = scratch.entry(&rewritten);
        let gone = scratch.registry("gone");
        let gone_path = scratch.entry(&gone);
        let vanished = scratch.registry("vanished");
        let vanished_path = scratch.entry(&vanished);

        let scan = scan_host_index(&index).unwrap();
        assert_eq!(scan.candidates.len(), 4);
        // Between the scan and the removal: one registry comes back, one
        // entry is rewritten malformed, and one entry vanishes.
        fs::create_dir(&recreated).unwrap();
        fs::write(&rewritten_path, "{").unwrap();
        fs::remove_file(&vanished_path).unwrap();

        let report = apply_host_index_prune(&index, scan);
        assert_eq!(report["failed"], json!([]), "{report}");
        let mut removed = index_row_paths(&report["removed"]);
        removed.sort();
        let mut expected = vec![
            gone_path.display().to_string(),
            vanished_path.display().to_string(),
        ];
        expected.sort();
        assert_eq!(removed, expected, "{report}");
        assert_index_kept(
            &report,
            &recreated_path,
            "registry-exists",
            Some(&recreated),
        );
        assert_index_kept(&report, &rewritten_path, "unproved-entry", None);
        assert!(recreated_path.is_file());
        assert_eq!(fs::read(&rewritten_path).unwrap(), b"{");
        assert!(fs::symlink_metadata(&gone_path).is_err());
    }

    #[test]
    fn coordinator_prune_index_absent_unreadable_and_read_only() {
        let scratch = IndexScratch::new("edges");
        let absent = scratch.root.join("absent-index");
        for apply in [false, true] {
            let report = prune_host_index_in(&absent, apply).unwrap();
            assert_eq!(report["schema"], json!(HOST_INDEX_PRUNE_SCHEMA));
            assert_eq!(report["apply"], json!(apply));
            assert_eq!(
                report[if apply { "removed" } else { "would_remove" }],
                json!([])
            );
            assert_eq!(report["kept"], json!([]));
            assert_eq!(report["failed"], json!([]));
            assert_eq!(report["ignored"], json!([]));
            assert!(
                fs::symlink_metadata(&absent).is_err(),
                "an absent index is never created"
            );
        }
        // An index that exists but cannot be listed fails whole, exit 75.
        let file = scratch.root.join("index-file");
        fs::write(&file, "not a directory").unwrap();
        let error = prune_host_index_in(&file, true).unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");

        // A read-only index: the deletion fails by name and the entry stays.
        let index = scratch.index();
        let gone = scratch.registry("gone");
        let gone_path = scratch.entry(&gone);
        fs::set_permissions(&index, fs::Permissions::from_mode(0o500)).unwrap();
        let report = prune_host_index_in(&index, true).unwrap();
        fs::set_permissions(&index, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(report["removed"], json!([]), "{report}");
        assert_eq!(
            index_row_paths(&report["failed"]),
            [gone_path.display().to_string()],
            "{report}"
        );
        assert!(
            report["failed"][0]["error"]
                .as_str()
                .is_some_and(|error| !error.is_empty()),
            "{report}"
        );
        assert!(gone_path.is_file());
    }
}
