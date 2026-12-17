//! Transferring a live owned agent between registries (#3144
//! agentctl-transfer-registration): admission, `--dry-run`, and a
//! flip whose one journal also covers Herdr's native workspace move
//! when the destination policy needs another workspace.
//!
//! The journal is published in both registries before anything moves,
//! and a rerun derives which halves are done from it, the hashed
//! files, and what Herdr reports. Staging goes before the workspace
//! move and publishing only after the moved pane is proved, so a
//! crash leaves the agent quiesced everywhere rather than drainable
//! in a workspace its record doesn't name. Rollback and the systemd
//! census remain their own slices and refuse or report unchecked by
//! name. Fixture registries and a fake Herdr are the only surface any
//! of this has run against.

use super::control::{ControlNode, CREATED_BY};
use super::direct_reports::{assigned_edge, live_reports, raw_cycle, span_warning, with_subject};
use super::*;

/// Schema of one transfer journal. V2 for every transfer, not only a
/// moving one: a build that read a workspace-move plan as an unknown
/// key could flip a registry without moving the pane, and no live
/// registry ran v1.
pub(super) const TRANSFER_SCHEMA: &str = "agentctl-transfer/v2";
/// Directory below each registry holding transfer journals.
pub(super) const TRANSFERS_DIRECTORY: &str = ".transfers";
/// Queue lanes that move whole, from the queue crate that writes them.
use agent_queue::queue::DIRECTORY_NAMES as QUEUE_LANES;
/// Per-agent files an interactive record may carry beside its queue.
/// Anything else refuses by name: a transfer that can't carry a file
/// whole doesn't drop it quietly.
const AGENT_FILES: [&str; 4] = [
    "agent.json",
    "output.json",
    "misroutes.jsonl",
    "readback.jsonl",
];

/// Options for `transfer-registration`.
#[derive(Clone, Debug)]
pub struct TransferOptions {
    /// Registry the agent moves to; it must already exist.
    pub to_registry: PathBuf,
    /// Destination manager, by current name.
    pub managed_by: Option<String>,
    /// Place the agent with no manager edge.
    pub clear_manager: bool,
    /// Designate the agent as the destination coordinator.
    pub as_coordinator: bool,
    /// Require this exact generation, raw token or printed marker.
    pub expected_token: Option<String>,
    /// Move the agent back under an earlier transfer's proof.
    pub rollback: Option<String>,
    /// Print the checked plan and journal; write nothing.
    pub dry_run: bool,
}

/// One registry as a journal names it: canonical path plus the
/// directory inode, so a replaced registry can't pass as the one
/// the plan checked. No device number: the revive journal already
/// learned `st_dev` doesn't survive a reboot on some filesystems.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct RegistryIdentity {
    pub path: String,
    pub inode: u64,
}

/// One file in a transfer manifest, by path below the agent directory
/// (or below the registry, for the progress declaration and lineage).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct ManifestEntry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// One live rename alias the transfer carries.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct CarriedAlias {
    pub old: String,
    pub created: f64,
    pub expires: f64,
}

/// One active chat binding the admission scan found. The row itself
/// isn't rewritten — the same token is what keeps it resolving — so
/// the journal records only which bridge, channel, and thread it is.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct BindingRow {
    pub bridge: String,
    pub channel_id: String,
    pub thread_id: String,
}

/// Herdr's native workspace move as a transfer journal plans it: the
/// presentation admission proved, and the exact destination workspace
/// the destination policy resolved to. The pane, tab, and possibly
/// terminal Herdr assigns aren't here, because Herdr chooses them
/// during the move; a rerun recovers them through the managed name,
/// which is the identity a standalone move already trusts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct WorkspaceMove {
    pub source_pane_id: String,
    pub source_tab_id: String,
    pub source_workspace_id: String,
    pub source_label: String,
    pub destination_workspace_id: String,
    pub destination_label: String,
}

/// The immutable plan one transfer publishes in both registries.
///
/// The phase isn't a field: a rerun derives it from this journal and
/// the hashed state it finds, because a phase counter updated in two
/// registries can disagree with both. Unknown keys are kept, as
/// everywhere else a newer build may have written first.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct TransferJournal {
    pub schema: String,
    pub transfer_id: String,
    pub created_at: f64,
    pub agent: String,
    pub token: String,
    pub pane_id: String,
    #[serde(default)]
    pub former_tokens: Vec<String>,
    pub source: RegistryIdentity,
    pub destination: RegistryIdentity,
    /// Destination `managed_by` edge; absent means no manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_by: Option<super::control::Edge>,
    pub as_coordinator: bool,
    /// Transfer this one rolls back, when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_of: Option<String>,
    /// The workspace move this journal also covers, when the
    /// destination policy doesn't match the pane's live label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_move: Option<WorkspaceMove>,
    pub record_sha256: String,
    /// The staged record's bytes before any workspace move: the source
    /// record with only its manager edge changed. A moving transfer
    /// derives its destination record from these bytes plus the proved
    /// live presentation, since Herdr assigns the new IDs mid-flip.
    pub staged_record_sha256: String,
    /// The dry-run report, journal excluded, so a real run and a
    /// resume print what admission promised.
    #[serde(default)]
    pub report: Value,
    /// Digest of the source state admission judged: every readable
    /// record, the designation, aliases, landing holds, settings, and
    /// standing journals. A flip that finds another digest re-runs
    /// admission instead of trusting this plan.
    pub source_state_sha256: String,
    /// The same for the destination, which is what proves which
    /// destination this journal planned — not merely its path.
    pub destination_state_sha256: String,
    /// The coordinator the destination had before, when this transfer
    /// designates the incoming agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_coordinator: Option<String>,
    /// Agent-directory files, `agent.json` included, in path order.
    pub manifest: Vec<ManifestEntry>,
    /// Registry-level files that move with the agent: its progress
    /// declaration and lineage, when they exist.
    #[serde(default)]
    pub carried: Vec<ManifestEntry>,
    #[serde(default)]
    pub aliases: Vec<CarriedAlias>,
    /// Names whose lineage travels: the agent, its former names, and
    /// its live aliases, in that order without repeats.
    #[serde(default)]
    pub lineage_names: Vec<String>,
    /// Bridges the binding scan checked, and the ones it couldn't.
    #[serde(default)]
    pub bridges_checked: Vec<String>,
    #[serde(default)]
    pub bridges_unchecked: Vec<String>,
    #[serde(default)]
    pub bindings: Vec<BindingRow>,
    #[serde(flatten)]
    pub unknown: crate::forward_compat::KeptKeys,
}

impl TransferJournal {
    /// Whether this journal is one this build could act on: its own
    /// schema, a real agent name, a journal id of the shape
    /// [`new_journal_id`] draws, two different registries, and a
    /// manifest that names the record it pins.
    pub(super) fn validate(&self) -> Result<()> {
        let bad = |why: &str| fail(format!("invalid transfer journal: {why}"));
        if self.schema != TRANSFER_SCHEMA {
            return Err(bad(&format!(
                "schema {:?}, expected {TRANSFER_SCHEMA}",
                self.schema
            )));
        }
        if self.transfer_id.len() != 32
            || !self
                .transfer_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(bad("transfer_id is not 32 lowercase hexadecimal digits"));
        }
        name(&self.agent).map_err(|_| bad("agent is not an agent name"))?;
        if self.token.is_empty() || self.pane_id.is_empty() || !self.created_at.is_finite() {
            return Err(bad("token or created_at is missing"));
        }
        if self.source == self.destination {
            return Err(bad("source and destination are one registry"));
        }
        if self.as_coordinator && self.managed_by.is_some() {
            return Err(bad("a coordinator placement carries no manager edge"));
        }
        if let Some(plan) = &self.workspace_move {
            if plan.source_pane_id != self.pane_id
                || plan.source_tab_id.is_empty()
                || plan.source_workspace_id.is_empty()
                || plan.source_label.is_empty()
                || plan.destination_workspace_id.is_empty()
                || plan.destination_label.is_empty()
                || plan.destination_workspace_id == plan.source_workspace_id
                || plan.destination_label == plan.source_label
            {
                return Err(bad(
                    "the workspace move doesn't name this journal's pane and a \
                     different destination workspace",
                ));
            }
        }
        let record = self
            .manifest
            .iter()
            .find(|entry| entry.path == "agent.json")
            .ok_or_else(|| bad("the manifest doesn't name agent.json"))?;
        if record.sha256 != self.record_sha256 {
            return Err(bad("record_sha256 disagrees with the manifest"));
        }
        let mut paths = BTreeSet::new();
        for entry in self.manifest.iter().chain(&self.carried) {
            if entry.path.is_empty()
                || entry.path.starts_with('/')
                || entry
                    .path
                    .split('/')
                    .any(|part| part == ".." || part.is_empty())
                || entry.sha256.len() != 64
                || !entry
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(bad(&format!(
                    "manifest entry {:?} is malformed",
                    entry.path
                )));
            }
            if !paths.insert(entry.path.as_str()) {
                return Err(bad(&format!("manifest names {:?} twice", entry.path)));
            }
        }
        // Coherence, not just shape: a journal whose parts disagree
        // with each other must never reach the flip.
        for digest in [&self.source_state_sha256, &self.destination_state_sha256] {
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(bad("a registry state digest is missing or malformed"));
            }
        }
        let mut tokens = BTreeSet::new();
        if !tokens.insert(self.token.as_str())
            || self
                .former_tokens
                .iter()
                .any(|token| token.is_empty() || !tokens.insert(token.as_str()))
        {
            return Err(bad("the token repeats among the former tokens"));
        }
        if let Some(edge) = &self.managed_by {
            if edge.agent == self.agent
                || edge.proof != "assigned"
                || edge.registry != self.destination.path
                || edge.token.is_empty()
                || tokens.contains(edge.token.as_str())
            {
                return Err(bad(
                    "the manager edge doesn't name an assigned destination manager",
                ));
            }
        }
        if self.previous_coordinator.is_some() && !self.as_coordinator {
            return Err(bad(
                "a previous coordinator without a coordinator placement",
            ));
        }
        if self.previous_coordinator.as_deref() == Some(self.agent.as_str()) {
            return Err(bad("the agent is its own previous coordinator"));
        }
        // The manifest is the real agent directory and nothing else.
        for entry in &self.manifest {
            if !known_agent_path(&entry.path) {
                return Err(bad(&format!(
                    "manifest path {:?} isn't state a transfer carries",
                    entry.path
                )));
            }
        }
        for entry in &self.carried {
            if !known_carried_path(&entry.path, &self.agent, &self.aliases, &self.lineage_names) {
                return Err(bad(&format!(
                    "carried path {:?} doesn't belong to this agent",
                    entry.path
                )));
            }
        }
        // Every live alias travels as its whole record file.
        let mut alias_names = BTreeSet::new();
        for alias in &self.aliases {
            if alias.old == self.agent
                || name(&alias.old).is_err()
                || !alias_names.insert(alias.old.as_str())
                || !alias.created.is_finite()
                || !alias.expires.is_finite()
                || alias.expires <= alias.created
            {
                return Err(bad(&format!("alias {:?} is incoherent", alias.old)));
            }
            if !self
                .carried
                .iter()
                .any(|entry| entry.path == format!("aliases/{}.json", alias.old))
            {
                return Err(bad(&format!(
                    "alias {:?} has no record file in the carried manifest",
                    alias.old
                )));
            }
        }
        if self.lineage_names.first().map(String::as_str) != Some(self.agent.as_str())
            || self
                .lineage_names
                .iter()
                .any(|carried| name(carried).is_err())
            || self.lineage_names.iter().collect::<BTreeSet<_>>().len() != self.lineage_names.len()
            || self
                .aliases
                .iter()
                .any(|alias| !self.lineage_names.contains(&alias.old))
        {
            return Err(bad(
                "lineage_names doesn't start with the agent and cover its aliases",
            ));
        }
        let checked: BTreeSet<&str> = self.bridges_checked.iter().map(String::as_str).collect();
        if checked.len() != self.bridges_checked.len()
            || self
                .bridges_unchecked
                .iter()
                .any(|bridge| checked.contains(bridge.as_str()))
            || self
                .bindings
                .iter()
                .any(|binding| !checked.contains(binding.bridge.as_str()))
        {
            return Err(bad(
                "the binding scope disagrees with itself: a bridge is checked and \
                 unchecked, or a binding names a bridge nobody checked",
            ));
        }
        Ok(())
    }
}

/// Whether one agent-directory path is state a transfer carries:
/// the record and its artifacts, the queue target binding, queue
/// items, and failed sidecars. Locks and atomic residue aren't state.
fn known_agent_path(path: &str) -> bool {
    if AGENT_FILES.contains(&path)
        || path == "queue/target.json"
        || path == "queue/failed-digest-shown.json"
    {
        return true;
    }
    let Some((lane, item)) = path
        .strip_prefix("queue/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    (QUEUE_LANES.contains(&lane)
        || lane
            .strip_prefix(crate::failed_digest::ARCHIVE_PREFIX)
            .is_some_and(|date| date.len() == 10))
        && !item.contains('/')
        && (item.ends_with(".json")
            || ((lane == agent_queue::queue::FAILED
                || lane == agent_queue::queue::CANCELLED
                || lane.starts_with(crate::failed_digest::ARCHIVE_PREFIX))
                && item.ends_with(".json.error")))
        && !item.starts_with('.')
}

/// Whether one carried path belongs to this agent: its progress
/// declaration, its whole alias records, and the lineage of its own
/// and its aliases' names.
fn known_carried_path(
    path: &str,
    agent: &str,
    aliases: &[CarriedAlias],
    lineage_names: &[String],
) -> bool {
    if path == format!(".progress/{agent}.json") {
        return true;
    }
    if aliases
        .iter()
        .any(|alias| path == format!("aliases/{}.json", alias.old))
    {
        return true;
    }
    let Some((name, rest)) = path
        .strip_prefix(".lineage/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    lineage_names.iter().any(|carried| carried == name)
        && (rest == "entries.jsonl"
            || rest
                .strip_prefix("handoffs/")
                .is_some_and(|file| !file.contains('/') && file.ends_with(".md")))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// One private regular file's manifest entry. A link, a pipe, or a
/// loose file where agent state belongs refuses by name.
fn manifest_entry(path: &Path, shown: &str) -> Result<ManifestEntry> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| fail(format!("transfer refused: cannot read {shown}: {error}")))?;
    let metadata = file
        .metadata()
        .map_err(|error| fail(format!("transfer refused: cannot inspect {shown}: {error}")))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(fail(format!(
            "transfer refused: {shown} is not a private owner-only regular file with one link"
        )));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| fail(format!("transfer refused: cannot read {shown}: {error}")))?;
    if bytes.len() as u64 != metadata.len() {
        return Err(fail(format!(
            "transfer refused: {shown} changed while it was read; rerun the dry run"
        )));
    }
    Ok(ManifestEntry {
        path: shown.to_owned(),
        bytes: metadata.len(),
        sha256: digest(&bytes),
    })
}

fn directory_entries(directory: &Path, what: &str) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)
        .map_err(|error| fail(format!("transfer refused: cannot list {what}: {error}")))?
    {
        let entry = entry.map_err(|error| fail(format!("transfer refused: {what}: {error}")))?;
        let name = entry.file_name().into_string().map_err(|_| {
            fail(format!(
                "transfer refused: {what} holds a name that isn't UTF-8"
            ))
        })?;
        names.push(name);
    }
    names.sort();
    Ok(names)
}

/// Every file below the agent directory the transfer carries, hashed,
/// plus the queue residue it deliberately doesn't: lock files (the
/// destination recreates its own), live claim locks, and recognised
/// atomic-write temporaries a crash left behind. The queue is the real
/// shape the queue crate writes — `target.json`, items, and failed
/// sidecars, each item decoded — and anything else refuses by name.
fn agent_manifest(directory: &Path) -> Result<(Vec<ManifestEntry>, Vec<String>)> {
    agent::validate_private_directory(directory, "agent directory", false)?;
    let mut manifest = Vec::new();
    let mut residue = Vec::new();
    for entry in directory_entries(directory, "the agent directory")? {
        let path = directory.join(&entry);
        if entry == "queue" {
            agent::validate_private_directory(&path, "queue directory", false)?;
            for lane in directory_entries(&path, "the queue")? {
                if lane == agent_queue::queue::DELIVERY_LOCK
                    || lane == agent_queue::queue::BINDING_LOCK
                {
                    residue.push(format!("queue/{lane}"));
                    continue;
                }
                if lane == crate::failed_digest::DIGEST_LOCK {
                    residue.push(format!("queue/{lane}"));
                    continue;
                }
                if lane == crate::failed_digest::SHOWN_FILE {
                    agent::read_private_json(&path.join(&lane))?;
                    manifest.push(manifest_entry(
                        &path.join(&lane),
                        "queue/failed-digest-shown.json",
                    )?);
                    continue;
                }
                if lane == agent_queue::queue::TARGET_BINDING {
                    // The binding a real send wrote: without it the
                    // destination queue isn't the same queue.
                    agent::read_private_json(&path.join(&lane))?;
                    manifest.push(manifest_entry(&path.join(&lane), "queue/target.json")?);
                    continue;
                }
                if agent::is_atomic_json_temporary(&path.join(&lane)).unwrap_or(false) {
                    residue.push(format!("queue/{lane}"));
                    continue;
                }
                let failed_archive = lane
                    .strip_prefix(crate::failed_digest::ARCHIVE_PREFIX)
                    .is_some_and(|date| {
                        date.len() == 10
                            && date.bytes().enumerate().all(|(at, b)| {
                                if matches!(at, 4 | 7) {
                                    b == b'-'
                                } else {
                                    b.is_ascii_digit()
                                }
                            })
                    });
                if !QUEUE_LANES.contains(&lane.as_str()) && !failed_archive {
                    return Err(fail(format!(
                        "transfer refused: queue/{lane} isn't a queue lane this build knows, \
                         so the transfer can't carry it whole"
                    )));
                }
                let lane_path = path.join(&lane);
                agent::validate_private_directory(&lane_path, "queue lane", false)?;
                let items = directory_entries(&lane_path, &format!("queue/{lane}"))?;
                for item in &items {
                    let item_path = lane_path.join(item);
                    if item.ends_with(".claim")
                        || agent::is_atomic_json_temporary(&item_path).unwrap_or(false)
                    {
                        residue.push(format!("queue/{lane}/{item}"));
                        continue;
                    }
                    if item.ends_with(".json.error") {
                        if lane != agent_queue::queue::FAILED
                            && lane != agent_queue::queue::CANCELLED
                            && !lane.starts_with(crate::failed_digest::ARCHIVE_PREFIX)
                            || !items
                                .iter()
                                .any(|held| Some(held.as_str()) == item.strip_suffix(".error"))
                        {
                            return Err(fail(format!(
                                "transfer refused: queue/{lane}/{item} is an error sidecar \
                                 with no failed item beside it"
                            )));
                        }
                        agent::read_private_json(&item_path)?;
                    } else if item.ends_with(".json") {
                        // Decoded by the queue crate's own reader, so a
                        // malformed item refuses here by name instead of
                        // arriving unreadable in the destination. Failed
                        // items stay raw: quarantine kept them as they were.
                        // A tombstone isn't a message and has no text.
                        if lane == agent_queue::queue::CANCEL {
                            let tombstone = agent::read_private_json(&item_path)?;
                            if tombstone["id"].as_str() != item.strip_suffix(".json")
                                || !tombstone["cancelled_at"].is_number()
                            {
                                return Err(fail(format!(
                                    "transfer refused: queue/cancel/{item} isn't a \
                                     cancellation tombstone for its own identifier"
                                )));
                            }
                        } else if lane != agent_queue::queue::FAILED && !failed_archive {
                            agent_queue::queue::load_message(&item_path).map_err(|error| {
                                fail(format!(
                                    "transfer refused: queue/{lane}/{item} doesn't decode: {error}"
                                ))
                            })?;
                        }
                    } else {
                        return Err(fail(format!(
                            "transfer refused: queue/{lane}/{item} isn't queue state this \
                             build knows, so the transfer can't carry it whole"
                        )));
                    }
                    manifest.push(manifest_entry(&item_path, &format!("queue/{lane}/{item}"))?);
                }
            }
        } else if AGENT_FILES.contains(&entry.as_str()) {
            manifest.push(manifest_entry(&path, &entry)?);
        } else if entry == "move.json" {
            return Err(fail(
                "transfer refused: a move intent stands in the agent directory; \
                 finish the move first",
            ));
        } else {
            return Err(fail(format!(
                "transfer refused: {entry} in the agent directory isn't state this build \
                 knows how to carry, so nothing moves in part"
            )));
        }
    }
    // One identifier, one state: an item in two lanes is a queue a
    // drain caught mid-move or a resurrection, and neither transfers.
    // A tombstone may stand beside its item, which is its whole job.
    let mut seen = BTreeMap::new();
    for entry in &manifest {
        let Some((lane, item)) = entry
            .path
            .strip_prefix("queue/")
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        if lane == agent_queue::queue::CANCEL || !item.ends_with(".json") {
            continue;
        }
        if let Some(held) = seen.insert(item.to_owned(), lane.to_owned()) {
            return Err(fail(format!(
                "transfer refused: queue item {item} stands in both {held}/ and \
                 {lane}/; let a drain settle it first"
            )));
        }
    }
    manifest.sort_by(|left, right| left.path.cmp(&right.path));
    residue.sort();
    Ok((manifest, residue))
}

/// Names whose lineage travels with the agent.
fn lineage_names(record: &AgentRecord, aliases: &[CarriedAlias]) -> Vec<String> {
    let mut names = vec![record.name.clone()];
    for former in record
        .name_history
        .iter()
        .map(|entry| entry.name.clone())
        .chain(record.former_names.iter().cloned())
        .chain(aliases.iter().map(|alias| alias.old.clone()))
    {
        if name(&former).is_ok() && !names.contains(&former) {
            names.push(former);
        }
    }
    names
}

/// Registry-level files that belong to this one agent, whole: its
/// progress declaration, every live alias record (unknown keys and
/// all), and the lineage of its own, former, and alias names —
/// entries and handoffs. A turnover journal standing anywhere in that
/// lineage refuses, because a turnover in progress owns the session.
/// A destination that already holds any of these names refuses too:
/// merging two histories under one name is nobody's dry run to guess.
fn carried_manifest(
    source: &Path,
    destination: &Path,
    agent_name: &str,
    aliases: &[CarriedAlias],
    lineage: &[String],
) -> Result<Vec<ManifestEntry>> {
    let mut carried = Vec::new();
    let progress = crate::progress_metric::path(source, agent_name);
    if fs::symlink_metadata(crate::progress_metric::path(destination, agent_name)).is_ok() {
        return Err(fail(format!(
            "transfer refused: the destination already holds a progress \
             declaration for {agent_name:?}; stale state under the incoming \
             name must not govern it"
        )));
    }
    if fs::symlink_metadata(&progress).is_ok() {
        crate::progress_metric::load(source, agent_name)?;
        carried.push(manifest_entry(
            &progress,
            &format!(".progress/{agent_name}.json"),
        )?);
    }
    for alias in aliases {
        carried.push(manifest_entry(
            &agent_queue::registry::aliases_directory(source).join(format!("{}.json", alias.old)),
            &format!("aliases/{}.json", alias.old),
        )?);
    }
    for name in lineage {
        let directory = source.join(crate::lineage::DIRECTORY).join(name);
        if fs::symlink_metadata(destination.join(crate::lineage::DIRECTORY).join(name)).is_ok() {
            return Err(fail(format!(
                "transfer refused: the destination already holds lineage for \
                 {name:?}, and two histories don't merge under one name"
            )));
        }
        if fs::symlink_metadata(&directory).is_err() {
            continue;
        }
        agent::validate_private_directory(&directory, "lineage directory", false)?;
        for entry in directory_entries(&directory, "the lineage")? {
            let path = directory.join(&entry);
            if entry == "turnover.json" {
                return Err(fail(format!(
                    "transfer refused: a turnover journal stands in the lineage of \
                     {name:?}; finish or abort that turnover first"
                )));
            } else if entry == "entries.jsonl" {
                carried.push(manifest_entry(
                    &path,
                    &format!(".lineage/{name}/entries.jsonl"),
                )?);
            } else if entry == "handoffs" {
                agent::validate_private_directory(&path, "handoff directory", false)?;
                for handoff in directory_entries(&path, "the handoffs")? {
                    if !handoff.ends_with(".md") {
                        return Err(fail(format!(
                            "transfer refused: .lineage/{name}/handoffs/{handoff} isn't \
                             a handoff this build knows"
                        )));
                    }
                    carried.push(manifest_entry(
                        &path.join(&handoff),
                        &format!(".lineage/{name}/handoffs/{handoff}"),
                    )?);
                }
            } else {
                return Err(fail(format!(
                    "transfer refused: .lineage/{name}/{entry} isn't lineage state \
                     this build knows how to carry"
                )));
            }
        }
    }
    carried.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(carried)
}

/// One registry's judged state as a digest: every readable record by
/// name, token, and bytes, the designation, alias records, landing
/// holds, settings, restore config, and standing journal names. This
/// is what a journal proves about which destination it planned, and a
/// flip that finds another digest re-runs admission.
fn registry_state_digest<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    snapshot: &super::direct_reports::Snapshot,
) -> Result<String> {
    let registry = &manager.registry;
    let file_digest = |path: &Path| -> Value {
        fs::read(path).map_or(Value::Null, |bytes| json!(digest(&bytes)))
    };
    let mut records = Vec::new();
    for record in &snapshot.records {
        records.push(json!({
            "name": record.name,
            "token": record.token,
            "record_sha256": file_digest(&manager.directory(&record.name)?.join("agent.json")),
        }));
    }
    let aliases_directory = agent_queue::registry::aliases_directory(registry);
    let mut aliases = Vec::new();
    if fs::symlink_metadata(&aliases_directory).is_ok() {
        for entry in directory_entries(&aliases_directory, "the aliases")? {
            aliases.push(
                json!({"file": entry, "sha256": file_digest(&aliases_directory.join(&entry))}),
            );
        }
    }
    let mut journals = Vec::new();
    // Never .transfers itself: publishing this journal must not
    // invalidate the digest the journal carries.
    for collection in [".restarts", ".revives", ".renames"] {
        let directory = registry.join(collection);
        if fs::symlink_metadata(&directory).is_ok() {
            journals.push(json!({
                "collection": collection,
                "files": directory_entries(&directory, collection)?,
            }));
        }
    }
    let state = json!({
        "records": records,
        "unreadable": snapshot.unreadable,
        "designated": snapshot.designated,
        "designation_sha256": file_digest(&registry.join(super::control::DESIGNATION_FILE)),
        "aliases": aliases,
        "landing_queue_sha256": file_digest(&crate::landing_queue::path(registry)),
        "settings_sha256": file_digest(&registry.join("settings.json")),
        "restore_sha256": file_digest(&registry.join("restore.json")),
        "journals": journals,
    });
    Ok(digest(state.to_string().as_bytes()))
}

fn registry_identity(registry: &Path, what: &str) -> Result<RegistryIdentity> {
    let canonical = fs::canonicalize(registry).map_err(|error| {
        fail(format!(
            "transfer refused: the {what} registry {} doesn't exist or can't be resolved: \
             {error}; the destination has to be a registry already",
            registry.display()
        ))
    })?;
    agent::validate_private_directory(&canonical, "agent registry", false)?;
    let metadata = fs::metadata(&canonical).map_err(|error| {
        fail(format!(
            "transfer refused: cannot inspect the {what} registry: {error}"
        ))
    })?;
    Ok(RegistryIdentity {
        path: canonical.display().to_string(),
        inode: metadata.ino(),
    })
}

/// Journals standing in one registry's transfer directory. An
/// unreadable or invalid one refuses: a transfer this build can't
/// judge might be exactly the one holding this agent.
pub(super) fn transfer_journals(registry: &Path) -> Result<Vec<TransferJournal>> {
    let directory = registry.join(TRANSFERS_DIRECTORY);
    if fs::symlink_metadata(&directory).is_err() {
        return Ok(Vec::new());
    }
    agent::validate_private_directory(&directory, "transfer journal directory", false)?;
    let mut journals = Vec::new();
    for entry in directory_entries(&directory, "the transfer journals")? {
        if !entry.ends_with(".json") {
            continue;
        }
        let path = directory.join(&entry);
        let document = agent::read_private_json(&path).map_err(|error| {
            fail(format!(
                "transfer refused: a transfer journal can't be read ({}): {error}",
                path.display()
            ))
        })?;
        let journal: TransferJournal = serde_json::from_value(document).map_err(|error| {
            fail(format!(
                "transfer refused: a transfer journal doesn't decode ({}): {error}",
                path.display()
            ))
        })?;
        journal.validate()?;
        journals.push(journal);
    }
    Ok(journals)
}

/// Restart journals naming this agent, current token or not: the flip
/// can't tell a standing restart from a stale one without the
/// restart command's own judgement, so admission sends the operator
/// there first.
fn pending_restarts(registry: &Path, agent_name: &str) -> Result<Vec<String>> {
    let directory = registry.join(".restarts");
    if fs::symlink_metadata(&directory).is_err() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in directory_entries(&directory, "the restart journals")? {
        if !entry.ends_with(".json") {
            continue;
        }
        let document = agent::read_private_json(&directory.join(&entry)).map_err(|error| {
            fail(format!(
                "transfer refused: a restart journal can't be read ({entry}): {error}"
            ))
        })?;
        if document["name"] == agent_name {
            found.push(entry);
        }
    }
    Ok(found)
}

/// Live aliases for one generation, read without pruning anything:
/// an expired alias is the dry run's to report, not to delete.
fn live_aliases<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    record: &AgentRecord,
) -> Result<(Vec<CarriedAlias>, Vec<String>)> {
    let directory = agent_queue::registry::aliases_directory(&manager.registry);
    if fs::symlink_metadata(&directory).is_err() {
        return Ok((Vec::new(), Vec::new()));
    }
    let now = unix_seconds();
    let (mut live, mut expired) = (Vec::new(), Vec::new());
    for entry in directory_entries(&directory, "the aliases")? {
        let Some(old) = entry.strip_suffix(".json") else {
            continue;
        };
        let Some(alias) = manager.read_alias(old)? else {
            continue;
        };
        if alias.token != record.token || alias.new != record.name {
            continue;
        }
        if alias.expired(now) {
            expired.push(alias.old);
        } else {
            live.push(CarriedAlias {
                old: alias.old,
                created: alias.created,
                expires: alias.expires,
            });
        }
    }
    Ok((live, expired))
}

/// Restore and bridge references to this agent in one registry, plus
/// what this slice didn't check. Services stay out of the command;
/// naming them is the operator's cue, and a paused record matters
/// here because its lifecycle still says running.
fn service_references(registry: &Path, agent_name: &str, paused: bool) -> Value {
    let mut references = Vec::new();
    let mut unchecked = vec![
        "systemd user units (watchers, bridges, timers): this slice doesn't query the \
         user manager"
            .to_owned(),
    ];
    let restore = registry.join("restore.json");
    match fs::symlink_metadata(&restore) {
        Err(_) => {}
        Ok(_) => match agent::read_private_json(&restore) {
            Ok(config) => {
                let named = |key: &str| {
                    config[key]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|item| item == agent_name))
                };
                if config["coordinator"] == agent_name {
                    references.push("restore.json coordinator".to_owned());
                }
                if named("agents") {
                    references.push("restore.json agents (pinned desired set)".to_owned());
                } else if config.get("agents").is_none() && !named("exclude") {
                    references.push(if paused {
                        "restore.json registry-derived desired set (the record is paused, \
                         and its running lifecycle would still revive it at boot)"
                            .to_owned()
                    } else {
                        "restore.json registry-derived desired set".to_owned()
                    });
                }
                if named("exclude") {
                    references.push("restore.json exclude".to_owned());
                }
                if config["also_registered"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|entry| entry["name"] == agent_name))
                {
                    references.push("restore.json also_registered".to_owned());
                }
                for key in ["early_units", "units"] {
                    if let Some(units) = config[key].as_array() {
                        for unit in units.iter().filter_map(Value::as_str) {
                            references.push(format!("restore.json {key}: {unit}"));
                        }
                    }
                }
            }
            Err(error) => unchecked.push(format!("restore.json can't be read: {error}")),
        },
    }
    let discovery = crate::chat_lookup::discovery_for_registry(registry);
    for candidate in &discovery.candidates {
        references.push(format!(
            "bridge registered for discovery: {}",
            candidate.state.display()
        ));
    }
    for path in &discovery.unchecked {
        unchecked.push(format!("bridge discovery unchecked: {}", path.display()));
    }
    for collection in [".inbox", "tab-hygiene.json", "settings.json"] {
        if fs::symlink_metadata(registry.join(collection)).is_ok() {
            references.push(format!(
                "{collection} stands in this registry and doesn't move"
            ));
        }
    }
    json!({"references": references, "unchecked": unchecked})
}

/// The profile a later restart would apply, resolved the way revive
/// resolves it, compared in memory: environment values never reach a
/// journal or a report.
pub(super) fn profile_check(
    record: &AgentRecord,
    source: &Path,
    destination: &Path,
) -> Result<Value> {
    let Some(profile) = record.profile.as_deref() else {
        return Ok(json!(null));
    };
    let resolve = |registry: &Path, what: &str| -> Result<(PathBuf, String)> {
        let root = crate::profiles::configuration_root(Path::new(&record.cwd), registry, false)
            .map_err(|error| {
                fail(format!(
                    "transfer refused: profile {profile:?} can't be resolved in the \
                         {what} registry: {error}"
                ))
            })?;
        let (path, profiles) = crate::profiles::load_profiles(&root, false)?;
        let found = profiles.get(profile).ok_or_else(|| {
            fail(format!(
                "transfer refused: profile {profile:?} doesn't exist in the {what} \
                 registry's configuration ({}), so a later restart there couldn't \
                 apply it; add the profile first",
                path.display()
            ))
        })?;
        Ok((path, format!("{found:?}")))
    };
    let (source_path, source_definition) = resolve(source, "source")?;
    let (destination_path, destination_definition) = resolve(destination, "destination")?;
    if source_definition != destination_definition {
        return Err(fail(format!(
            "transfer refused: profile {profile:?} is defined differently in the \
             destination configuration ({}) than in the source ({}), and a restart \
             applies the current definition; make them agree first",
            destination_path.display(),
            source_path.display()
        )));
    }
    Ok(json!({
        "name": profile,
        "source_config": source_path,
        "destination_config": destination_path,
        "definition_matches": true,
    }))
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Plan transferring one live owned agent to another registry
    /// (#3144): admission and the journal, workspace move included
    /// when the destination policy needs one.
    ///
    /// The dry run writes nothing in either registry and takes no
    /// registry, lifecycle, queue, or pane lock. An existing bridge
    /// state lock may be taken shared for the binding scan, exactly as
    /// the rename scan takes it, because no lock file is made and a
    /// writer holding it past a short retry refuses instead.
    fn transfer_admission(&self, agent_name: &str, options: &TransferOptions) -> Result<Value> {
        if options.rollback.is_some() {
            return Err(refused(
                "transfer refused: --rollback isn't implemented yet (#3144 first slice \
                 is journal, admission, and --dry-run); nothing changed",
            ));
        }
        if options.managed_by.is_some() == options.clear_manager {
            return Err(refused(
                "transfer refused: placement is explicit, so give exactly one of \
                 --managed-by NAME or --clear-manager",
            ));
        }
        if options.as_coordinator && !options.clear_manager {
            return Err(refused(
                "transfer refused: --as-coordinator requires --clear-manager, because \
                 a root with a manager edge is a cycle the tree would hide",
            ));
        }
        name(agent_name)?;
        if let Some(manager) = options.managed_by.as_deref() {
            name(manager)?;
            if manager == agent_name {
                return Err(refused("transfer refused: an agent can't manage itself"));
            }
        }
        let source = registry_identity(&self.registry, "source")?;
        let destination = registry_identity(&options.to_registry, "destination")?;
        if source == destination {
            return Err(refused(
                "transfer refused: source and destination are one registry; \
                 `agentctl manage` and `agentctl delegate` move edges inside it",
            ));
        }
        let other = ManagedAgents::new(self.client, Path::new(&destination.path))?;

        // The exact current name only: an alias is reported, never
        // resolved or pruned by a dry run.
        let record = self.read_record(agent_name).map_err(|error| {
            if self.read_alias(agent_name).ok().flatten().is_some() {
                fail(format!(
                    "transfer refused: {agent_name:?} is an alias, not a registered \
                     name; name the agent itself"
                ))
            } else {
                error
            }
        })?;
        self.require_record_backend(&record)?;
        if options
            .expected_token
            .as_deref()
            .is_some_and(|expected| !token_matches(expected, &record.token))
        {
            return Err(refused(format!(
                "transfer refused: agent {agent_name:?} was replaced since it was read"
            )));
        }
        if record.lifecycle != "running"
            || record.mode != "interactive"
            || record.backend != "herdr"
            || !matches!(record.adapter.as_str(), "herdr" | "herdr-pane")
            || record.agentcloud.is_some()
        {
            return Err(refused(format!(
                "transfer refused: this slice carries a live owned interactive Herdr \
                 agent, and {agent_name:?} is lifecycle {:?}, mode {:?}, adapter {:?}, \
                 backend {:?}; foreign, relay, tmux, headless, and cloud records wait \
                 for their own slices",
                record.lifecycle, record.mode, record.adapter, record.backend
            )));
        }
        let pane = record.pane_id.clone().ok_or_else(|| {
            fail(format!(
                "transfer refused: agent {agent_name:?} records no pane to prove live"
            ))
        })?;
        // Liveness from the record and the live pane itself, never
        // from an absent probe error.
        let info = self.checked(&record)?;
        // Adoption's proof, not merely a resolved name: the live
        // terminal and tab are the record's, and a native record
        // needs an anchor or an observed session behind it.
        if record.terminal_id.is_some() && info.terminal_id != record.terminal_id {
            return Err(fail(format!(
                "transfer refused: pane {pane:?} holds terminal {:?}, not the \
                 recorded {:?}",
                info.terminal_id, record.terminal_id
            )));
        }
        if record.tab_id.is_some() && info.tab_id.is_some() && info.tab_id != record.tab_id {
            return Err(fail(format!(
                "transfer refused: pane {pane:?} sits in tab {:?}, not the recorded {:?}",
                info.tab_id, record.tab_id
            )));
        }
        if record.harness_anchor().is_none() && record.observed_session_value().is_none() {
            return Err(fail(format!(
                "transfer refused: {agent_name:?} has neither a pinned harness \
                 process nor an observed session, so name and directory are all \
                 that would prove it live"
            )));
        }
        if let Some(disagreement) = record.session_disagreement() {
            return Err(fail(format!(
                "transfer refused: the session selectors of {agent_name:?} disagree \
                 ({}); no caller may choose between them",
                disagreement
                    .iter()
                    .map(|(field, _)| *field)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if record.harness_anchor().is_some_and(|anchor| {
            !self
                .client
                .verify_harness_identity(&pane, anchor)
                .unwrap_or(false)
        }) {
            return Err(fail(format!(
                "transfer refused: the pinned harness process of {agent_name:?} isn't \
                 the pane's foreground program any more"
            )));
        }

        let source_snapshot = self.direct_snapshot()?;
        let destination_snapshot = other.direct_snapshot()?;
        for (what, snapshot) in [
            ("source", &source_snapshot),
            ("destination", &destination_snapshot),
        ] {
            if !snapshot.unreadable.is_empty() {
                return Err(refused(format!(
                    "transfer refused: unreadable records in the {what} registry count \
                     for nobody and might claim this pane: {}; run `agentctl doctor` there",
                    snapshot.unreadable.join(", ")
                )));
            }
            if snapshot.designation_unresolved {
                return Err(refused(format!(
                    "transfer refused: the {what} registry's designated coordinator \
                     doesn't resolve to a readable record, so the tree can't be judged"
                )));
            }
        }
        if source_snapshot.designated.as_deref() == Some(agent_name) {
            return Err(refused(format!(
                "transfer refused: {agent_name:?} is the source registry's designated \
                 coordinator; designate a successor there first"
            )));
        }
        // Pending work on either side, journals first: a transfer
        // standing anywhere near this agent is judged by its own
        // command, never stepped over.
        for (what, manager, registry) in [
            ("source", self, Path::new(&source.path)),
            ("destination", &other, Path::new(&destination.path)),
        ] {
            if let Some(journal) = transfer_journals(registry)?
                .into_iter()
                .find(|journal| journal.agent == agent_name || journal.token == record.token)
            {
                return Err(refused(format!(
                    "transfer refused: transfer {} for {:?} already stands in the \
                     {what} registry; finish or roll that one back first",
                    journal.transfer_id, journal.agent
                )));
            }
            manager.refuse_pending_rename(&[agent_name])?;
            let restarts = pending_restarts(registry, agent_name)?;
            if !restarts.is_empty() {
                return Err(refused(format!(
                    "transfer refused: {} restart journal(s) for {agent_name:?} stand \
                     in the {what} registry; finish that restart first",
                    restarts.len()
                )));
            }
        }
        if self.read_move_intent(&record)?.is_some() {
            return Err(refused(format!(
                "transfer refused: a move of {agent_name:?} is incomplete; rerun \
                 `agentctl move {agent_name}` first"
            )));
        }
        self.transfer_plan(
            &record,
            &info,
            &other,
            &source,
            &destination,
            &source_snapshot,
            &destination_snapshot,
            options,
        )
    }

    /// The workspace move admission plans, or `None` when the
    /// destination has no policy or the pane already matches it.
    ///
    /// Only an owned native Herdr agent moves: its managed name follows
    /// the pane, and that name plus the harness anchor is what a rerun
    /// recovers the presentation Herdr assigned by. Every other record
    /// refuses here, before any write, with its key named.
    fn transfer_workspace_move(
        &self,
        record: &AgentRecord,
        info: &AgentPaneInfo,
        other: &ManagedAgents<'_, A>,
    ) -> Result<Option<WorkspaceMove>> {
        let Some(policy) = other.project_workspace()? else {
            return Ok(None);
        };
        let label = self.client.workspace_label(&info.workspace_id)?;
        if label == policy {
            return Ok(None);
        }
        let agent_name = record.name.as_str();
        let pane = record.pane_id.as_deref().expect("checked by the caller");
        if record.adapter != "herdr" {
            return Err(refused(format!(
                "transfer refused: workspace policy {policy:?} in the destination \
                 configuration doesn't match the pane's live label {label:?}, and \
                 adapter {:?} can't move natively: a custom pane is reported to \
                 Herdr under its harness kind, so no managed name could recover \
                 the pane Herdr assigns after a crash. This command won't fake \
                 the manual sequence — announce the promotion, wait for \
                 {agent_name:?} to reach its own safe point, stop the source \
                 record with `agentctl stop {agent_name}`, then resume the same \
                 native session in the destination with `agentctl start \
                 {agent_name} --resume SESSION` under its profile, accepting \
                 that the token, queue history with its duplicate suppression, \
                 slot, and identity proofs don't survive that dance. Fixing the \
                 destination policy to {label:?} is the other honest option, \
                 and this lane then transfers without moving",
                record.adapter
            )));
        }
        if record.harness_anchor().is_none() {
            return Err(refused(format!(
                "transfer refused: workspace policy {policy:?} needs a native \
                 workspace move, and {agent_name:?} carries no pinned harness \
                 process to prove the pane Herdr assigns is still this process; \
                 run `agentctl anchor {agent_name}` first"
            )));
        }
        let (Some(tab), Some(workspace)) = (record.tab_id.clone(), record.workspace_id.clone())
        else {
            return Err(refused(format!(
                "transfer refused: {agent_name:?} records no tab or workspace, so \
                 a native workspace move to {policy:?} has no source presentation \
                 to journal"
            )));
        };
        if workspace != info.workspace_id || info.tab_id.as_deref() != Some(tab.as_str()) {
            return Err(refused(format!(
                "transfer refused: pane {pane:?} sits in tab {:?} of workspace \
                 {:?}, not the recorded tab {tab:?} of workspace {workspace:?}",
                info.tab_id, info.workspace_id
            )));
        }
        if self.client.agent_pane(agent_name)? != pane {
            return Err(refused(format!(
                "transfer refused: the managed Herdr name {agent_name:?} doesn't \
                 point at the recorded pane {pane:?}, so a workspace move would \
                 have no recovery identity"
            )));
        }
        let panes = self.client.panes()?;
        let presentations: Vec<&Pane> = panes
            .iter()
            .filter(|entry| entry.pane_id == pane)
            .collect();
        if presentations.len() != 1
            || presentations[0].tab_id != tab
            || presentations[0].workspace_id != workspace
        {
            return Err(refused(format!(
                "transfer refused: expected one source presentation of pane \
                 {pane:?} in tab {tab:?}, found {}",
                presentations.len()
            )));
        }
        if panes
            .iter()
            .filter(|entry| entry.workspace_id == workspace && entry.tab_id == tab)
            .count()
            != 1
        {
            return Err(refused(format!(
                "transfer refused: tab {tab:?} of {agent_name:?} contains another \
                 pane, and Herdr's native move takes one pane into a fresh tab; \
                 give the lane its own tab first"
            )));
        }
        // The destination must already exist under one label, exactly
        // as a standalone move requires; formation owns creating it.
        let destination = self
            .client
            .workspace_id_for_label(&policy)?
            .ok_or_else(|| {
                refused(format!(
                    "transfer refused: workspace policy {policy:?} in the \
                     destination configuration names a workspace that does not \
                     exist, while the pane's live label is {label:?}; create that \
                     workspace first"
                ))
            })?;
        if self.client.workspace_label(&destination)? != policy {
            return Err(refused(format!(
                "transfer refused: destination workspace {destination:?} changed \
                 its label during resolution, so it isn't {policy:?} any more"
            )));
        }
        if destination == workspace {
            return Err(refused(format!(
                "transfer refused: workspace policy {policy:?} resolves to the \
                 pane's own workspace {workspace:?} under another label {label:?}"
            )));
        }
        Ok(Some(WorkspaceMove {
            source_pane_id: pane.to_owned(),
            source_tab_id: tab,
            source_workspace_id: workspace,
            source_label: label,
            destination_workspace_id: destination,
            destination_label: policy,
        }))
    }

    /// Destination admission, placement, and the journal itself.
    /// Split from the entry only so each half stays readable; the
    /// checks run in the order a refusal should name them.
    #[allow(clippy::too_many_arguments)]
    fn transfer_plan(
        &self,
        record: &AgentRecord,
        info: &AgentPaneInfo,
        other: &ManagedAgents<'_, A>,
        source: &RegistryIdentity,
        destination: &RegistryIdentity,
        source_snapshot: &super::direct_reports::Snapshot,
        destination_snapshot: &super::direct_reports::Snapshot,
        options: &TransferOptions,
    ) -> Result<Value> {
        let agent_name = record.name.as_str();
        let pane = record.pane_id.as_deref().expect("checked by the caller");
        // What adoption refuses in the destination, key by key.
        if fs::symlink_metadata(other.directory(agent_name)?).is_ok() {
            return Err(refused(format!(
                "transfer refused: name {agent_name:?} already exists in the \
                 destination registry"
            )));
        }
        if let Some(alias) = other.read_alias(agent_name)? {
            if !alias.expired(unix_seconds()) {
                return Err(refused(format!(
                    "transfer refused: {agent_name:?} is a live alias of {:?} in the \
                     destination registry",
                    alias.new
                )));
            }
        }
        if let Some(owner) = other.claim_owner(pane, record.terminal_id.as_deref(), None)? {
            let key = if destination_snapshot
                .record(&owner)
                .is_some_and(|held| held.pane_id.as_deref() == Some(pane))
            {
                format!("pane {pane:?}")
            } else {
                format!(
                    "terminal {:?}",
                    record.terminal_id.as_deref().unwrap_or_default()
                )
            };
            return Err(refused(format!(
                "transfer refused: {key} is already claimed by {owner:?} in the \
                 destination registry"
            )));
        }
        // Every session selector under its own provider, asserted
        // included, against every live, pending-claim, and archived
        // owner — never the first owner alone, which a same-seat
        // archive could use to mask a second one.
        {
            let mut owners: Vec<AgentRecord> = destination_snapshot.records.clone();
            owners.extend(revive::pending_claim_records(&other.registry)?);
            owners.extend(other.archived_records());
            let mut checked = BTreeSet::new();
            for (field, value) in record.recorded_session_selectors() {
                let Some(provider) = record.selector_provider(field) else {
                    continue;
                };
                if !checked.insert((provider.to_owned(), value.to_owned())) {
                    continue;
                }
                for owner in &owners {
                    if owner.answers_to(&record.token) || record.answers_to(&owner.token) {
                        continue;
                    }
                    if Self::record_binds_session(owner, provider, value) {
                        return Err(refused(format!(
                            "transfer refused: {field} names a {provider:?} session \
                             already bound to {:?} in the destination registry",
                            owner.name
                        )));
                    }
                }
            }
        }
        if destination_snapshot.records.iter().any(|held| {
            held.answers_to(&record.token)
                || record
                    .former_tokens()
                    .iter()
                    .any(|former| held.answers_to(former))
        }) {
            return Err(refused(
                "transfer refused: a destination record already answers to this \
                 agent's token or a former token",
            ));
        }
        // A policy the pane doesn't match joins Herdr's native move
        // to this journal, or refuses by name before any write.
        let workspace_move = self.transfer_workspace_move(record, info, other)?;
        // Landing holds are name-keyed chains, not token proof.
        for (what, registry) in [
            ("source", Path::new(&source.path)),
            ("destination", Path::new(&destination.path)),
        ] {
            let queue = crate::landing_queue::load(&crate::landing_queue::path(registry))?;
            if let Some(hold) = queue.holds.iter().find(|hold| {
                hold.released_at.is_none() && (hold.name == agent_name || hold.after == agent_name)
            }) {
                return Err(refused(format!(
                    "transfer refused: an active landing hold in the {what} registry \
                     names {agent_name:?} ({:?} after {:?}); holds are name-keyed chains \
                     that don't travel, so settle it first",
                    hold.name, hold.after
                )));
            }
        }
        let (aliases, expired_aliases) = live_aliases(self, record)?;
        for alias in &aliases {
            if fs::symlink_metadata(other.directory(&alias.old)?).is_ok()
                || other.read_alias(&alias.old)?.is_some()
            {
                return Err(refused(format!(
                    "transfer refused: live alias {:?} collides with a name or alias \
                     in the destination registry",
                    alias.old
                )));
            }
        }
        // Revive readiness in the destination, judged against the
        // record: the profile refresh revive would plan, the launch
        // environment its files must satisfy, and the slot it names.
        let mut profile = profile_check(
            record,
            Path::new(&source.path),
            Path::new(&destination.path),
        )?;

        if record.profile.is_some() {
            let (_, changed) = other.refreshed_from_profile(record).map_err(|error| {
                fail(format!(
                    "transfer refused: a revive in the destination couldn't apply \
                     the profile of {agent_name:?}: {error}"
                ))
            })?;
            profile["drift_from_record"] = json!(changed);
        }
        let launch_env = other.project_launch_env().map_err(|error| {
            fail(format!(
                "transfer refused: the destination launch environment isn't ready: {error}"
            ))
        })?;
        if let Some(slot) = record.slot.as_deref() {
            let project = record.slot_project.as_deref().ok_or_else(|| {
                fail(format!(
                    "transfer refused: {agent_name:?} names slot {slot:?} with no slot project"
                ))
            })?;
            if !Path::new(project).is_dir() || !Path::new(&record.cwd).is_dir() {
                return Err(fail(format!(
                    "transfer refused: slot {slot:?} or the recorded working \
                     directory of {agent_name:?} doesn't exist any more"
                )));
            }
        }
        let launch_env_ready = launch_env.is_some();

        // Placement on the simulated destination tree. The cap warns,
        // as adoption does: this lane already exists.
        let manager_record = match options.managed_by.as_deref() {
            Some(manager) => Some(
                destination_snapshot
                    .record(manager)
                    .ok_or_else(|| {
                        refused(format!(
                            "transfer refused: manager {manager:?} has no readable \
                             record in the destination registry"
                        ))
                    })?
                    .clone(),
            ),
            None => None,
        };
        if let Some(manager) = &manager_record {
            if !matches!(manager.lifecycle.as_str(), "running" | "starting") {
                return Err(refused(format!(
                    "transfer refused: manager {:?} isn't live in the destination \
                     registry (lifecycle {:?})",
                    manager.name, manager.lifecycle
                )));
            }
        }
        let edge = manager_record.as_ref().map(|manager| {
            assigned_edge(
                &destination_snapshot.registry,
                &manager.name,
                &manager.token,
            )
        });
        let node = ControlNode {
            name: record.name.clone(),
            token: record.token.clone(),
            former_tokens: record.former_tokens(),
            managed_by: edge.clone(),
            reachable: true,
        };
        // Judged under the designation the transfer would leave: as
        // coordinator the incoming agent is the root, so the old
        // coordinator and every root answer to it.
        let (after_nodes, after_tree) = if options.as_coordinator {
            destination_snapshot.simulate_designated(&BTreeMap::new(), Some(node), Some(agent_name))
        } else {
            destination_snapshot.simulate(&BTreeMap::new(), Some(node))
        };
        if raw_cycle(&after_tree, agent_name) {
            return Err(refused(format!(
                "transfer refused: placing {agent_name:?} there would make a cycle \
                 in the destination tree"
            )));
        }
        let (cap, mut warnings) = other.cap_and_warnings(destination_snapshot, true);
        let effective_manager = after_tree.parents.get(agent_name).cloned().flatten();
        let previous_coordinator = options
            .as_coordinator
            .then(|| destination_snapshot.designated.clone())
            .flatten();
        let mut counts = json!(null);
        if options.as_coordinator {
            let reports = live_reports(&after_nodes, &after_tree, agent_name);
            if let Some(cap) = cap {
                if reports.len() > cap {
                    warnings.push(format!(
                        "direct reports: transfer leaves coordinator {agent_name:?} with {} \
                         effective direct reports, over direct_report_cap {cap}; the \
                         lane already exists, so this warns rather than refusing",
                        reports.len()
                    ));
                }
            }
            warnings.extend(span_warning(agent_name, reports.len(), cap));
            counts = json!({
                "coordinator": agent_name,
                "previous_coordinator": previous_coordinator,
                "reports_after": reports,
                // Unmanaged roots count for nobody against the cap, and
                // they still answer to the new coordinator in the tree.
                "roots_after": after_tree
                    .parents
                    .iter()
                    .filter(|(_, parent)| parent.as_deref() == Some(agent_name))
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>(),
                "direct_report_cap": cap,
            });
        } else if let Some(manager) = effective_manager.as_deref() {
            let current = destination_snapshot.tree(&destination_snapshot.nodes());
            let before = live_reports(&destination_snapshot.nodes(), &current, manager);
            let after = with_subject(live_reports(&after_nodes, &after_tree, manager), agent_name);
            if let Some(cap) = cap {
                if after.len() > cap {
                    warnings.push(format!(
                        "direct reports: transfer leaves manager {manager:?} with {} \
                         effective direct reports, over direct_report_cap {cap}; the \
                         lane already exists, so this warns rather than refusing",
                        after.len()
                    ));
                }
            }
            warnings.extend(span_warning(manager, after.len(), cap));
            counts = json!({
                "manager": manager,
                "before": before.len(),
                "after": after.len(),
                "direct_report_cap": cap,
            });
        }
        // Children stay where they are and get named.
        let source_nodes = source_snapshot.nodes();
        let source_tree = source_snapshot.tree(&source_nodes);
        let children_left = live_reports(&source_nodes, &source_tree, agent_name);

        // A queue bound to another target than the record's refuses
        // every send today; a transfer doesn't launder that.
        // By directory, never through queue(): alias resolution there
        // prunes an expired alias, and a dry run writes nothing.
        {
            let queue = self.directory(agent_name)?.join("queue");
            if agent::queue_binding_mismatch(&queue, &self.target(record)?)?.is_some() {
                return Err(refused(format!(
                    "transfer refused: the queue of {agent_name:?} is bound to \
                     another target than the record's; rebind it first"
                )));
            }
        }
        let (manifest, queue_residue) = agent_manifest(&self.directory(agent_name)?)?;
        let lineage = lineage_names(record, &aliases);
        let carried = carried_manifest(
            Path::new(&source.path),
            Path::new(&destination.path),
            agent_name,
            &aliases,
            &lineage,
        )?;
        let record_sha256 = manifest
            .iter()
            .find(|entry| entry.path == "agent.json")
            .map(|entry| entry.sha256.clone())
            .ok_or_else(|| fail("transfer refused: the agent directory holds no agent.json"))?;
        let scan = self.scan_chat_bindings(agent_name, &Self::binding_tokens(record), &[])?;
        // The staged record differs only in its manager edge, encoded
        // exactly as the atomic writer encodes it.
        let staged_record_sha256 = {
            let mut document =
                agent::read_private_json(&self.directory(agent_name)?.join("agent.json"))?;
            match &edge {
                Some(edge) => {
                    document["managed_by"] =
                        serde_json::to_value(edge).map_err(|error| fail(error.to_string()))?;
                }
                None => {
                    document
                        .as_object_mut()
                        .map(|object| object.remove("managed_by"));
                }
            }
            digest(
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&document)
                        .map_err(|error| fail(error.to_string()))?
                )
                .as_bytes(),
            )
        };
        let mut journal = TransferJournal {
            schema: TRANSFER_SCHEMA.to_owned(),
            transfer_id: new_journal_id()?,
            created_at: unix_seconds(),
            agent: record.name.clone(),
            token: record.token.clone(),
            pane_id: pane.to_owned(),
            former_tokens: record.former_tokens(),
            source: source.clone(),
            destination: destination.clone(),
            managed_by: edge,
            as_coordinator: options.as_coordinator,
            rollback_of: None,
            workspace_move: workspace_move.clone(),
            record_sha256,
            staged_record_sha256,
            report: json!(null),
            source_state_sha256: registry_state_digest(self, source_snapshot)?,
            destination_state_sha256: registry_state_digest(other, destination_snapshot)?,
            previous_coordinator: previous_coordinator.clone(),
            manifest,
            carried,
            aliases,
            lineage_names: lineage,
            bridges_checked: scan
                .bridges
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            bridges_unchecked: scan
                .unchecked
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            bindings: scan
                .matched
                .iter()
                .map(|(bridge, binding)| BindingRow {
                    bridge: bridge.display().to_string(),
                    channel_id: binding.channel_id.clone(),
                    thread_id: binding.thread_id.clone(),
                })
                .collect(),
            unknown: Default::default(),
        };
        journal.validate()?;
        // The journal round-trips through its own schema before the
        // plan claims it: a shape the flip couldn't read back is a
        // dry-run failure here, not a surprise mid-transfer.
        let document = serde_json::to_value(&journal)
            .map_err(|error| fail(format!("transfer journal doesn't encode: {error}")))?;
        let read_back: TransferJournal = serde_json::from_value(document.clone())
            .map_err(|error| fail(format!("transfer journal doesn't decode: {error}")))?;
        if read_back != journal {
            return Err(fail(
                "transfer journal doesn't round-trip through its schema",
            ));
        }
        let report = json!({
            "dry_run": true,
            "agent": agent_name,
            "token": record.token,
            "source": source.path,
            "destination": destination.path,
            "placement": {
                "managed_by": options.managed_by,
                "clear_manager": options.clear_manager,
                "as_coordinator": options.as_coordinator,
                "effective_manager": effective_manager,
            },
            "counts": counts,
            "warnings": warnings,
            "children_left_behind": children_left,
            "expired_aliases_left_behind": expired_aliases,
            "profile": profile,
            "destination_launch_env": launch_env_ready,
            "identity": {
                "adapter": record.adapter,
                "harness": record.harness,
                "pane_id": record.pane_id,
                "tab_id": record.tab_id,
                "workspace_id": record.workspace_id,
                "terminal_id": record.terminal_id,
                "slot": record.slot,
                "slot_project": record.slot_project,
                "purpose": record.purpose(),
                "pinned": record.pinned_explicit(),
                "standing": record.standing(),
                "paused": record.paused,
                "created_by": record.edge(CREATED_BY).map(|edge| edge.agent),
                "environment_names": record.environment_names,
                "has_launch_spec": record.launch_spec.is_some(),
                "has_goal": record.goal.is_some(),
            },
            "services": {
                "source": service_references(Path::new(&source.path), agent_name, record.paused),
                "destination": service_references(Path::new(&destination.path), agent_name, record.paused),
            },
            "queue_residue_left_behind": queue_residue,
            "previous_coordinator": previous_coordinator,
            // The move the journal covers, when there is one. Herdr
            // assigns the new pane and tab during the flip, so a dry
            // run names the exact destination workspace and says the
            // presentation will change rather than inventing IDs.
            "workspace_move": workspace_move.as_ref().map(|plan| json!({
                "source_pane_id": plan.source_pane_id,
                "source_tab_id": plan.source_tab_id,
                "source_workspace_id": plan.source_workspace_id,
                "source_label": plan.source_label,
                "destination_workspace_id": plan.destination_workspace_id,
                "destination_label": plan.destination_label,
                "presentation_reassigned_by_herdr": true,
                "process_and_conversation_unchanged": true,
            })),
            "not_implemented": [
                "rollback as a reverse transfer",
                "systemd unit census for watchers, bridges, and timers",
                "bridge repointing and one bridge per channel",
            ],
        });
        journal.report = report.clone();
        journal.validate()?;
        let document = serde_json::to_value(&journal)
            .map_err(|error| fail(format!("transfer journal doesn't encode: {error}")))?;
        let read_back: TransferJournal = serde_json::from_value(document.clone())
            .map_err(|error| fail(format!("transfer journal doesn't decode: {error}")))?;
        if read_back != journal {
            return Err(fail(
                "transfer journal doesn't round-trip through its schema",
            ));
        }
        self.closing_recheck(&journal, other)?;
        let mut plan = report;
        plan["journal"] = document;
        Ok(plan)
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The closing recheck: a lockless plan describes one moment only
    /// when everything it judged still stands. Both snapshots are
    /// taken again, so a destination record created meanwhile is in
    /// the new list rather than invisible, and the record, manifest,
    /// and carried state hash again to the same bytes. Anything that
    /// moved refuses, and the operator reruns the plan.
    pub(super) fn closing_recheck(
        &self,
        journal: &TransferJournal,
        other: &ManagedAgents<'_, A>,
    ) -> Result<()> {
        let moved = |what: &str| {
            refused(format!(
                "transfer refused: {what} changed while the plan was judged; rerun the dry run"
            ))
        };
        let current = self.read_record(&journal.agent)?;
        if current.token != journal.token {
            return Err(moved("the agent's generation"));
        }
        if registry_state_digest(self, &self.direct_snapshot()?)? != journal.source_state_sha256 {
            return Err(moved("the source registry"));
        }
        if registry_state_digest(other, &other.direct_snapshot()?)?
            != journal.destination_state_sha256
        {
            return Err(moved("the destination registry"));
        }
        let (manifest, _) = agent_manifest(&self.directory(&journal.agent)?)?;
        if manifest != journal.manifest {
            return Err(moved("the agent directory or its queue"));
        }
        let carried = carried_manifest(
            Path::new(&journal.source.path),
            Path::new(&journal.destination.path),
            &journal.agent,
            &journal.aliases,
            &journal.lineage_names,
        )?;
        if carried != journal.carried {
            return Err(moved("the carried progress, aliases, or lineage"));
        }
        // Files standing still isn't one moment when the pane moved
        // under the plan, so a moving journal reproves its source
        // presentation here too.
        if journal.workspace_move.is_some()
            && !matches!(self.transfer_move_state(journal, &current), Ok(None))
        {
            return Err(moved("the pane's live presentation"));
        }
        Ok(())
    }
}

std::thread_local! {
    /// The transfer this thread is itself running, so its own journal
    /// doesn't quiesce its own admission and designation.
    pub(super) static TRANSFER_IN_PROGRESS: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// Crash injection for the flip tests, in rename's pattern.
    pub(super) static FAIL_TRANSFER_AT: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn transfer_step(step: &'static str) -> Result<()> {
    if FAIL_TRANSFER_AT.with(|at| *at.borrow()) == Some(step) {
        return Err(fail(format!("simulated crash {step}")));
    }
    Ok(())
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Refuse any of `names` while a transfer journal reserves it
    /// (#3144): the pending journal is what makes the in-between
    /// states safe, because drains, sends, and lifecycle verbs all
    /// refuse the named agent until the same command finishes it.
    pub(super) fn refuse_pending_transfer(&self, names: &[&str]) -> Result<()> {
        let own = TRANSFER_IN_PROGRESS.with(|at| at.borrow().clone());
        for journal in transfer_journals(&self.registry)? {
            if own.as_deref() == Some(journal.transfer_id.as_str()) {
                continue;
            }
            if names.iter().any(|name| {
                *name == journal.agent || journal.aliases.iter().any(|alias| alias.old == *name)
            }) {
                let halves = match &journal.workspace_move {
                    Some(plan) => format!(
                        ", with the workspace move to {:?} and the registry flip \
                         owed together under one journal",
                        plan.destination_label
                    ),
                    None => String::new(),
                };
                return Err(fail(format!(
                    "transfer of {:?} to {} is incomplete{halves}; rerun the same \
                     `agentctl transfer-registration {}` command to finish it",
                    journal.agent, journal.destination.path, journal.agent
                )));
            }
        }
        Ok(())
    }
}

fn ensure_private(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(path)
            .map_err(|error| fail(format!("cannot create {}: {error}", path.display())))?;
    }
    agent::validate_private_directory(path, "transfer directory", false)
}

/// Copy one manifested file, verifying the bytes on both sides. A
/// destination that already holds the exact bytes is a rerun; any
/// other bytes are state this journal didn't create.
fn copy_manifested(source: &Path, destination: &Path, entry: &ManifestEntry) -> Result<()> {
    if let Ok(bytes) = fs::read(destination) {
        if digest(&bytes) == entry.sha256 {
            return Ok(());
        }
        if !destination
            .components()
            .any(|part| part.as_os_str() == TRANSFERS_DIRECTORY)
        {
            return Err(fail(format!(
                "transfer refused: {} already holds other bytes than the journal planned",
                destination.display()
            )));
        }
        // Unproved staging from a crash: replaced below, never trusted.
        // The removal is what makes that true, since the copy itself
        // creates the file new.
        fs::remove_file(destination).map_err(|error| {
            fail(format!(
                "cannot replace unproved staging {}: {error}",
                destination.display()
            ))
        })?;
    }
    let bytes = fs::read(source).map_err(|error| {
        fail(format!(
            "transfer refused: cannot read {}: {error}",
            source.display()
        ))
    })?;
    if digest(&bytes) != entry.sha256 {
        return Err(refused(format!(
            "transfer refused: {} changed since the journal was planned",
            entry.path
        )));
    }
    ensure_private(
        destination
            .parent()
            .expect("a manifested file has a parent"),
    )?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(destination)
        .map_err(|error| fail(format!("cannot stage {}: {error}", destination.display())))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| fail(format!("cannot stage {}: {error}", destination.display())))?;
    agent::sync_directory(destination.parent().expect("parent"))
}

fn verify_manifested(directory: &Path, entries: &[ManifestEntry], skip_record: bool) -> Result<()> {
    for entry in entries {
        if skip_record && entry.path == "agent.json" {
            continue;
        }
        let bytes = fs::read(directory.join(&entry.path)).map_err(|error| {
            fail(format!(
                "transfer proof failed: {} is missing: {error}",
                entry.path
            ))
        })?;
        if digest(&bytes) != entry.sha256 {
            return Err(fail(format!(
                "transfer proof failed: {} doesn't hash to the journal",
                entry.path
            )));
        }
    }
    Ok(())
}

/// The presentation Herdr assigned a moved pane, proved live rather
/// than remembered in a second journal.
#[derive(Clone, Debug, Eq, PartialEq)]
struct MovedPresentation {
    pane_id: String,
    tab_id: String,
    workspace_id: String,
    terminal_id: Option<String>,
}

/// One JSON document's digest, in the exact bytes the atomic writer
/// would leave.
fn document_digest(document: &Value) -> Result<String> {
    Ok(digest(
        format!(
            "{}\n",
            serde_json::to_string_pretty(document).map_err(|error| fail(error.to_string()))?
        )
        .as_bytes(),
    ))
}

/// The one destination record a journal allows: the source bytes with
/// the settled manager edge, plus Herdr's proved presentation when the
/// journal moved the pane. A moving record is always flat, because
/// admission required the harness anchor only a flat record carries.
fn destination_record(
    mut document: Value,
    journal: &TransferJournal,
    moved: Option<&MovedPresentation>,
) -> Result<Value> {
    match &journal.managed_by {
        Some(edge) => {
            document["managed_by"] =
                serde_json::to_value(edge).map_err(|error| fail(error.to_string()))?;
        }
        None => {
            document
                .as_object_mut()
                .map(|object| object.remove("managed_by"));
        }
    }
    if let Some(moved) = moved {
        document["pane_id"] = json!(moved.pane_id);
        document["tab_id"] = json!(moved.tab_id);
        document["workspace_id"] = json!(moved.workspace_id);
        document["terminal_id"] = json!(moved.terminal_id);
    }
    Ok(document)
}

/// The queue target binding for a moved pane, in the queue crate's own
/// shape: a session binding doesn't mention the pane, and a pane
/// binding names the new one, exactly as a standalone move rebinds it.
fn moved_queue_target(record: &AgentRecord, moved: &MovedPresentation) -> Result<Value> {
    let (session_agent, session_value) = record.routing_session();
    agent::binding(&Target {
        pane_id: Some(moved.pane_id.clone()),
        session_agent,
        session_value,
        expected_agent: record.expected_agent(),
        expected_workspace: None,
        expected_cwd: Some(PathBuf::from(&record.cwd)),
    })
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Which side of the workspace move Herdr is on: `None` while the
    /// recorded pane still stands proved in its source tab, or the
    /// presentation Herdr assigned. The managed name is the recovery
    /// identity, as it is for a standalone move, and the harness anchor
    /// must still be the pane's foreground program on either side.
    /// Anything else is a disagreement the journal won't guess through.
    fn transfer_move_state(
        &self,
        journal: &TransferJournal,
        record: &AgentRecord,
    ) -> Result<Option<MovedPresentation>> {
        let plan = journal
            .workspace_move
            .as_ref()
            .expect("a moving journal carries its plan");
        let standing = |owed: &str, why: String| {
            fail(format!(
                "transfer journal {} for {:?} stands: {owed}; {why}. The agent is \
                 drainable nowhere while the journal stands, and rerunning the \
                 same `agentctl transfer-registration {}` command finishes it \
                 once Herdr agrees again",
                journal.transfer_id, journal.agent, journal.agent
            ))
        };
        let owed = format!(
            "the workspace move from {:?} to {:?} and the registry flip are \
             still owed together",
            plan.source_label, plan.destination_label
        );
        let Some(anchor) = record.harness_anchor() else {
            return Err(standing(
                &owed,
                "the record carries no pinned harness process any more".to_owned(),
            ));
        };
        let named = self.client.agent_pane(&journal.agent).map_err(|error| {
            standing(
                &owed,
                format!("Herdr won't say where the managed name points: {error}"),
            )
        })?;
        let panes = self.client.panes().map_err(|error| {
            standing(&owed, format!("Herdr won't list its panes: {error}"))
        })?;
        let prove = |pane: &str, label: &str| -> Result<AgentPaneInfo> {
            let (session_agent, session_value) = record.routing_session();
            let info = agent::resolve_target(
                self.client,
                &Target {
                    pane_id: Some(pane.to_owned()),
                    session_agent,
                    session_value,
                    expected_agent: record.expected_agent(),
                    expected_workspace: Some(label.to_owned()),
                    expected_cwd: Some(PathBuf::from(&record.cwd)),
                },
            )
            .map_err(|error| standing(&owed, format!("pane {pane:?} won't prove: {error}")))?;
            if !self
                .client
                .verify_harness_identity(pane, anchor)
                .unwrap_or(false)
            {
                return Err(standing(
                    &owed,
                    format!(
                        "the pinned harness process isn't the foreground program \
                         of pane {pane:?} any more"
                    ),
                ));
            }
            Ok(info)
        };
        if named == plan.source_pane_id {
            let presentations: Vec<&Pane> = panes
                .iter()
                .filter(|entry| entry.pane_id == plan.source_pane_id)
                .collect();
            if presentations.len() != 1
                || presentations[0].tab_id != plan.source_tab_id
                || presentations[0].workspace_id != plan.source_workspace_id
                || panes
                    .iter()
                    .filter(|entry| {
                        entry.workspace_id == plan.source_workspace_id
                            && entry.tab_id == plan.source_tab_id
                    })
                    .count()
                    != 1
            {
                return Err(standing(
                    &owed,
                    format!(
                        "Herdr puts the recorded pane {:?} in {} presentation(s), \
                         not alone in tab {:?} of workspace {:?}",
                        plan.source_pane_id,
                        presentations.len(),
                        plan.source_tab_id,
                        plan.source_workspace_id
                    ),
                ));
            }
            prove(&plan.source_pane_id, &plan.source_label)?;
            return Ok(None);
        }
        if panes
            .iter()
            .any(|entry| entry.pane_id == plan.source_pane_id)
        {
            return Err(standing(
                &owed,
                format!(
                    "both the recorded pane {:?} and the named pane {named:?} are live",
                    plan.source_pane_id
                ),
            ));
        }
        let presentations: Vec<&Pane> = panes
            .iter()
            .filter(|entry| entry.pane_id == named)
            .collect();
        if presentations.len() != 1 {
            return Err(standing(
                &owed,
                format!(
                    "the managed name points at {named:?}, which Herdr lists {} times",
                    presentations.len()
                ),
            ));
        }
        let presentation = presentations[0];
        if presentation.workspace_id != plan.destination_workspace_id {
            return Err(standing(
                &owed,
                format!(
                    "Herdr puts the named pane {named:?} in workspace {:?}, not \
                     the journal's destination {:?}",
                    presentation.workspace_id, plan.destination_workspace_id
                ),
            ));
        }
        if panes
            .iter()
            .filter(|entry| {
                entry.workspace_id == presentation.workspace_id
                    && entry.tab_id == presentation.tab_id
            })
            .count()
            != 1
        {
            return Err(standing(
                &owed,
                format!(
                    "tab {:?} holding the moved pane contains another pane",
                    presentation.tab_id
                ),
            ));
        }
        let info = prove(&named, &plan.destination_label)?;
        if record.terminal_id.is_some() && info.terminal_id.is_none() {
            return Err(standing(
                &owed,
                format!("Herdr reports no terminal for the moved pane {named:?}"),
            ));
        }
        Ok(Some(MovedPresentation {
            pane_id: named,
            tab_id: presentation.tab_id.clone(),
            workspace_id: presentation.workspace_id.clone(),
            // A terminal the record never pinned stays unpinned, as a
            // standalone move leaves it; a pinned one follows Herdr
            // only under the anchor proof above.
            terminal_id: record.terminal_id.as_ref().and(info.terminal_id),
        }))
    }

    /// Move the pane, or derive that Herdr already did. A Herdr error
    /// or a returned presentation Herdr itself disagrees with leaves
    /// the journal standing; the rerun recovers from live state, which
    /// is how a standalone move treats the same window.
    fn ensure_transfer_move(
        &self,
        journal: &TransferJournal,
        record: &AgentRecord,
    ) -> Result<MovedPresentation> {
        if let Some(moved) = self.transfer_move_state(journal, record)? {
            return Ok(moved);
        }
        let plan = journal
            .workspace_move
            .as_ref()
            .expect("a moving journal carries its plan");
        transfer_step("before-workspace-move")?;
        let returned = self
            .client
            .move_pane_to_new_tab(
                &plan.source_pane_id,
                &plan.destination_workspace_id,
                &journal.agent,
            )
            .map_err(|error| {
                fail(format!(
                    "transfer journal {} for {:?} stands: the workspace move to \
                     {:?} is still owed, because Herdr refused the move: {error}; \
                     rerun the same `agentctl transfer-registration {}` command",
                    journal.transfer_id,
                    journal.agent,
                    plan.destination_label,
                    journal.agent
                ))
            })?;
        transfer_step("after-workspace-move")?;
        let Some(moved) = self.transfer_move_state(journal, record)? else {
            return Err(fail(format!(
                "transfer journal {} for {:?} stands: Herdr reported a move to \
                 {:?} and still puts the managed name on the recorded pane; \
                 rerun the same command once Herdr agrees with itself",
                journal.transfer_id, journal.agent, plan.destination_label
            )));
        };
        if moved.pane_id != returned.pane_id
            || moved.tab_id != returned.tab_id
            || moved.workspace_id != returned.workspace_id
        {
            return Err(fail(format!(
                "transfer journal {} for {:?} stands: the workspace move happened \
                 and Herdr's returned presentation disagrees with the one it now \
                 lists, so the registry flip is still owed; rerun the same \
                 command to recover from live state",
                journal.transfer_id, journal.agent
            )));
        }
        Ok(moved)
    }

    /// Execute or resume one journalled transfer. The phase derives
    /// from the journal and the hashed state standing, never from a
    /// counter, so a crash at any step reruns to the same end state.
    fn execute_transfer(
        &self,
        journal: &TransferJournal,
        other: &ManagedAgents<'_, A>,
    ) -> Result<Value> {
        let agent_name = journal.agent.as_str();
        let source = Path::new(&journal.source.path);
        let destination = Path::new(&journal.destination.path);
        let document = serde_json::to_value(journal)
            .map_err(|error| fail(format!("transfer journal doesn't encode: {error}")))?;
        // 1. The journal stands in both registries before anything moves.
        for registry in [source, destination] {
            let directory = registry.join(TRANSFERS_DIRECTORY);
            ensure_private(&directory)?;
            let path = directory.join(format!("{}.json", journal.transfer_id));
            match agent::read_private_json(&path) {
                Ok(held) if held == document => {}
                Ok(_) => {
                    return Err(fail(
                        "transfer refused: a journal with this id holds another plan",
                    ));
                }
                Err(_) => agent::atomic_json(&path, &document)?,
            }
            transfer_step("between-journals")?;
        }
        transfer_step("after-journals")?;

        let staging = destination
            .join(TRANSFERS_DIRECTORY)
            .join(&journal.transfer_id)
            .join("staged");
        let staged_agent = staging.join("agent");
        let staged_carried = staging.join("carried");
        let source_agent = self.directory(agent_name)?;
        let active = other.directory(agent_name)?;
        let archive = source.join(".transfer-proof").join(&journal.transfer_id);
        // The generation as it stands on whichever side holds it, and
        // the source record's document: the archive keeps that document
        // once the source directory goes, which is what lets a late
        // rerun derive the one destination record the journal allows.
        let base_record = self
            .read_record(agent_name)
            .or_else(|_| other.read_record(agent_name))?;
        if base_record.token != journal.token {
            return Err(fail(
                "transfer proof failed: the standing record is another generation",
            ));
        }
        let base_document = [source_agent.join("agent.json"), archive.join("agent.json")]
            .iter()
            .find_map(|path| agent::read_private_json(path).ok());
        // The document has to be the one the journal planned, judged by
        // the staged bytes it would produce: a moving transfer derives
        // its destination record from this document, so an unbound
        // document would let a changed record prove itself.
        if let Some(document) = &base_document {
            if document_digest(&destination_record(document.clone(), journal, None)?)?
                != journal.staged_record_sha256
            {
                return Err(refused(
                    "transfer refused: the source record changed since the journal \
                     was planned",
                ));
            }
        }
        let moving = journal.workspace_move.is_some();
        // 2. Stage outside the active namespace, from the source while
        // it stands, before the pane moves: staging is the half that
        // can fail for dull reasons, and it shouldn't fail with the
        // pane already in another workspace. The staged record differs
        // only in its manager edge so far. A moving queue's target
        // isn't copied, because the move rebinds it in staging below;
        // its source bytes still hash against the journal first.
        if fs::symlink_metadata(&active).is_err() {
            for entry in journal.manifest.iter().filter(|entry| {
                entry.path != "agent.json" && !(moving && entry.path == "queue/target.json")
            }) {
                copy_manifested(
                    &source_agent.join(&entry.path),
                    &staged_agent.join(&entry.path),
                    entry,
                )?;
                transfer_step("inside-copies")?;
            }
            if moving {
                if let Some(entry) = journal
                    .manifest
                    .iter()
                    .find(|entry| entry.path == "queue/target.json")
                {
                    let bytes = fs::read(source_agent.join(&entry.path)).map_err(|error| {
                        fail(format!("transfer refused: cannot read {}: {error}", entry.path))
                    })?;
                    if digest(&bytes) != entry.sha256 {
                        return Err(refused(format!(
                            "transfer refused: {} changed since the journal was planned",
                            entry.path
                        )));
                    }
                }
            }
            let Some(document) = base_document.clone() else {
                return Err(fail(
                    "transfer proof failed: neither the source nor its archive \
                     holds the journal's record",
                ));
            };
            ensure_private(&staged_agent)?;
            agent::atomic_json(
                &staged_agent.join("agent.json"),
                &destination_record(document, journal, None)?,
            )?;
            for entry in &journal.carried {
                copy_manifested(
                    &source.join(&entry.path),
                    &staged_carried.join(&entry.path),
                    entry,
                )?;
            }
        }
        transfer_step("after-staging")?;

        // 3. The workspace move, under the old pane's lock and the
        // source queue locks the caller holds, so no drain types while
        // Herdr reassigns the presentation. The new pane's lock joins
        // them as soon as Herdr has proved it. Publishing waits for
        // this proof, so flipped but not moved isn't a state the
        // ordering can produce; a published record whose pane is back
        // in the source presentation is a hand move, and it refuses.
        let mut moved = None;
        let mut _moved_pane_lock = None;
        if let Some(plan) = &journal.workspace_move {
            let presentation = if fs::symlink_metadata(&active).is_ok() {
                let Some(presentation) = self.transfer_move_state(journal, &base_record)?
                else {
                    return Err(fail(format!(
                        "transfer journal {} for {agent_name:?} stands: the registry \
                         flip published the destination record, and Herdr puts the \
                         pane back in its source presentation in {:?}, which this \
                         ordering never produces; move the pane back to {:?} by hand \
                         or settle the disagreement, then rerun the same command",
                        journal.transfer_id, plan.source_label, plan.destination_label
                    )));
                };
                presentation
            } else {
                self.ensure_transfer_move(journal, &base_record)?
            };
            _moved_pane_lock = Some(self.pane_lock(&presentation.pane_id)?);
            if let Some(owner) = other.claim_owner(
                &presentation.pane_id,
                presentation.terminal_id.as_deref(),
                Some(agent_name),
            )? {
                return Err(fail(format!(
                    "transfer journal {} for {agent_name:?} stands: the workspace \
                     move happened, and destination record {owner:?} now claims \
                     pane {:?} or its terminal, so the registry flip is still \
                     owed; settle that record, then rerun the same command",
                    journal.transfer_id, presentation.pane_id
                )));
            }
            if fs::symlink_metadata(&active).is_err() {
                let Some(document) = base_document.clone() else {
                    return Err(fail(
                        "transfer proof failed: neither the source nor its archive \
                         holds the journal's record",
                    ));
                };
                agent::atomic_json(
                    &staged_agent.join("agent.json"),
                    &destination_record(document, journal, Some(&presentation))?,
                )?;
                if journal
                    .manifest
                    .iter()
                    .any(|entry| entry.path == "queue/target.json")
                {
                    ensure_private(&staged_agent.join("queue"))?;
                    agent::atomic_json(
                        &staged_agent.join("queue/target.json"),
                        &moved_queue_target(&base_record, &presentation)?,
                    )?;
                }
                transfer_step("after-move-transform")?;
            }
            moved = Some(presentation);
        }

        // 4. Prove the destination copy before it becomes the record:
        // every manifested byte, the record's token and edge, and the
        // queue decoded again where it stands. A moving transfer's
        // expected record and queue target are derivations, not journal
        // constants, because Herdr assigned those IDs above.
        let proof_root = if fs::symlink_metadata(&active).is_ok() {
            active.clone()
        } else {
            staged_agent.clone()
        };
        let expected_record = match (&moved, base_document.clone()) {
            (Some(presentation), Some(document)) => document_digest(&destination_record(
                document,
                journal,
                Some(presentation),
            )?)?,
            (Some(_), None) => {
                return Err(fail(
                    "transfer proof failed: neither the source nor its archive \
                     holds the journal's record",
                ));
            }
            (None, _) => journal.staged_record_sha256.clone(),
        };
        let expected_target = match &moved {
            Some(presentation) => {
                Some(document_digest(&moved_queue_target(&base_record, presentation)?)?)
            }
            None => None,
        };
        let planned: Vec<_> = journal
            .manifest
            .iter()
            .map(|entry| {
                let sha256 = if entry.path == "agent.json" {
                    expected_record.clone()
                } else if entry.path == "queue/target.json" {
                    expected_target.clone().unwrap_or_else(|| entry.sha256.clone())
                } else {
                    entry.sha256.clone()
                };
                ManifestEntry {
                    sha256,
                    ..entry.clone()
                }
            })
            .collect();
        verify_manifested(&proof_root, &planned, true)?;
        if digest(&fs::read(proof_root.join("agent.json")).unwrap_or_default()) != expected_record
        {
            return Err(fail(
                "transfer proof failed: the staged record isn't the planned bytes",
            ));
        }
        {
            let (fresh, _) = agent_manifest(&proof_root)?;
            // Byte lengths may differ with the edge and the new IDs.
            let shape = |entries: &[ManifestEntry]| {
                entries
                    .iter()
                    .map(|e| (e.path.clone(), e.sha256.clone()))
                    .collect::<Vec<_>>()
            };
            if shape(&fresh) != shape(&planned) {
                return Err(fail(
                    "transfer proof failed: the staged directory isn't the planned manifest",
                ));
            }
        }
        let staged_record: AgentRecord =
            serde_json::from_value(agent::read_private_json(&proof_root.join("agent.json"))?)
                .map_err(|error| {
                    fail(format!(
                        "transfer proof failed: the record doesn't decode: {error}"
                    ))
                })?;
        if staged_record.token != journal.token || staged_record.name != agent_name {
            return Err(fail(
                "transfer proof failed: the staged record is another agent",
            ));
        }
        // Live identity again, from the staged record itself.
        let _ = other.checked(&staged_record)?;
        transfer_step("after-proof")?;

        // 5. Carried state first, then the agent directory by rename.
        // The journal quiesces the name throughout, so the order is
        // never visible as a drainable half.
        if fs::symlink_metadata(&active).is_err() {
            for entry in &journal.carried {
                copy_manifested(
                    &staged_carried.join(&entry.path),
                    &destination.join(&entry.path),
                    entry,
                )?;
            }
            transfer_step("after-carried")?;
            ensure_private(active.parent().expect("agents directory"))?;
            fs::rename(&staged_agent, &active)
                .map_err(|error| fail(format!("cannot publish the transferred agent: {error}")))?;
            agent::sync_directory(active.parent().expect("agents directory"))?;
        }
        transfer_step("after-publish")?;

        // 6. Read the destination back in place. Only this proof lets
        // the source archive.
        let read_back = other.read_record(agent_name)?;
        if read_back.token != journal.token {
            return Err(fail(
                "transfer proof failed: the destination read-back is another generation",
            ));
        }
        verify_manifested(&active, &planned, true)?;
        verify_manifested(destination, &journal.carried, false)?;
        let mut designation = json!(null);
        if journal.as_coordinator {
            designation = other.coordinator_set(agent_name)?;
        }
        transfer_step("after-designation")?;

        // 7. The source becomes proof, not a second copy: the journal,
        // the record as it stood, and no queue items at all.
        if fs::symlink_metadata(&source_agent).is_ok() {
            ensure_private(&archive)?;
            let proof = archive.join("transfer.json");
            if fs::symlink_metadata(&proof).is_err() {
                let record = agent::read_private_json(&source_agent.join("agent.json"))?;
                agent::atomic_json(&archive.join("agent.json"), &record)?;
                if let (Some(plan), Some(presentation)) = (&journal.workspace_move, &moved) {
                    agent::atomic_json(
                        &archive.join("workspace-move.json"),
                        &json!({
                            "plan": plan,
                            "pane_id": presentation.pane_id,
                            "tab_id": presentation.tab_id,
                            "workspace_id": presentation.workspace_id,
                            "terminal_id": presentation.terminal_id,
                        }),
                    )?;
                }
                agent::atomic_json(&proof, &document)?;
            }
            transfer_step("after-archive-proof")?;
            fs::remove_dir_all(&source_agent)
                .map_err(|error| fail(format!("cannot retire the source agent: {error}")))?;
            agent::sync_directory(source_agent.parent().expect("agents directory"))?;
        }
        for entry in &journal.carried {
            let path = source.join(&entry.path);
            if fs::symlink_metadata(&path).is_ok() {
                fs::remove_file(&path)
                    .map_err(|error| fail(format!("cannot retire {}: {error}", entry.path)))?;
            }
        }
        transfer_step("after-source-retired")?;
        // The label the journal commits under, proved one last time: a
        // pane moved by hand during designation or archiving keeps the
        // journal standing instead of becoming drainable elsewhere.
        if let Some(presentation) = &moved {
            if self.transfer_move_state(journal, &base_record)?.as_ref() != Some(presentation) {
                return Err(fail(format!(
                    "transfer journal {} for {agent_name:?} stands: the registry \
                     flip is done and Herdr's presentation of the pane changed \
                     under it, so clearing the journal is still owed; settle the \
                     pane, then rerun the same command",
                    journal.transfer_id
                )));
            }
        }

        // 8. The journals go last, source first: the destination stays
        // quiesced until its own journal goes.
        for registry in [source, destination] {
            let directory = registry.join(TRANSFERS_DIRECTORY);
            let staged = directory.join(&journal.transfer_id);
            if fs::symlink_metadata(&staged).is_ok() {
                fs::remove_dir_all(&staged)
                    .map_err(|error| fail(format!("cannot clear staging: {error}")))?;
            }
            let path = directory.join(format!("{}.json", journal.transfer_id));
            if fs::symlink_metadata(&path).is_ok() {
                fs::remove_file(&path)
                    .map_err(|error| fail(format!("cannot clear the transfer journal: {error}")))?;
                agent::sync_directory(&directory)?;
            }
            transfer_step("during-cleanup")?;
        }
        let mut result = journal.report.clone();
        result["dry_run"] = json!(false);
        result["transferred"] = json!(agent_name);
        result["transfer_id"] = json!(journal.transfer_id);
        result["archive"] = json!(archive);
        result["designation"] = designation;
        result["moved_presentation"] = json!(moved.as_ref().map(|presentation| json!({
            "pane_id": presentation.pane_id,
            "tab_id": presentation.tab_id,
            "workspace_id": presentation.workspace_id,
            "terminal_id": presentation.terminal_id,
        })));
        Ok(result)
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Transfer one live owned agent to another registry (#3144), or
    /// plan it with `--dry-run`. The flip stages outside the active
    /// namespace, publishes under the pane lock, and archives the
    /// source only after destination proof and read-back; a standing
    /// journal resumes instead of planning again.
    pub fn transfer_registration(
        &self,
        agent_name: &str,
        options: &TransferOptions,
    ) -> Result<Value> {
        if options.rollback.is_some() {
            return Err(refused(
                "transfer refused: --rollback isn't implemented yet (#3144); nothing changed",
            ));
        }
        if options.dry_run {
            return self.transfer_admission(agent_name, options);
        }
        name(agent_name)?;
        let source = registry_identity(&self.registry, "source")?;
        let destination = registry_identity(&options.to_registry, "destination")?;
        if source == destination {
            return Err(refused(
                "transfer refused: source and destination are one registry",
            ));
        }
        let other = ManagedAgents::new(self.client, Path::new(&destination.path))?;
        // Locks in the global order, both registries in canonical
        // order so opposite transfers queue instead of deadlocking:
        // binding, lifecycle, identity, then the source queue and the
        // pane across the flip itself.
        let ordered: Vec<&ManagedAgents<'_, A>> = if source.path <= destination.path {
            vec![self, &other]
        } else {
            vec![&other, self]
        };
        let mut binding = Vec::new();
        for manager in &ordered {
            binding.push(chat_binding_lock(&manager.registry)?);
        }
        let mut lifecycle = Vec::new();
        for manager in &ordered {
            lifecycle.push(manager.lock(agent_name)?);
        }
        let mut identity = Vec::new();
        for manager in &ordered {
            identity.push(manager.identity_lock()?);
        }
        // Queue writers first: digest, then delivery and binding, in
        // the order an acknowledgement already uses. Admission plans
        // the manifest under them, never before them.
        let queue = self.directory(agent_name)?.join("queue");
        let digest_lock =
            if fs::symlink_metadata(&queue).is_ok() {
                Some(crate::failed_digest::digest_lock(&queue).map_err(|error| {
                    fail(format!("cannot take the failed digest lock: {error}"))
                })?)
            } else {
                None
            };
        let queue_locks = self.queue_locks(agent_name)?;
        let standing = transfer_journals(Path::new(&source.path))?
            .into_iter()
            .chain(transfer_journals(Path::new(&destination.path))?)
            .find(|journal| journal.agent == agent_name);
        let journal = match standing {
            Some(journal) => {
                if journal.source.path != source.path
                    || journal.destination.path != destination.path
                    || journal.as_coordinator != options.as_coordinator
                    || journal.managed_by.as_ref().map(|edge| edge.agent.as_str())
                        != options.managed_by.as_deref()
                {
                    return Err(refused(format!(
                        "transfer refused: transfer {} for {agent_name:?} already stands \
                         with another destination or placement; rerun the same command",
                        journal.transfer_id
                    )));
                }
                journal
            }
            None => {
                // Admission under the locks, so the journal describes
                // the state the flip is about to change.
                let plan = self.transfer_admission(agent_name, options)?;
                serde_json::from_value(plan["journal"].clone())
                    .map_err(|error| fail(format!("transfer journal doesn't decode: {error}")))?
            }
        };
        let pane_lock = self.pane_lock(&journal.pane_id)?;
        // Resume revalidates the world the plan judged, minus the
        // transfer's own intermediate state: registry inodes, the
        // expected token, live pane and session, profile and policy,
        // neighbors, holds, and designation. State digests can't
        // stand still across the flip's own writes, so the checks run
        // again by name instead of by digest.
        if journal.source.inode != source.inode || journal.destination.inode != destination.inode {
            return Err(refused(
                "transfer refused: a registry was replaced since the journal was planned",
            ));
        }
        if options
            .expected_token
            .as_deref()
            .is_some_and(|expected| !token_matches(expected, &journal.token))
        {
            return Err(refused(
                "transfer refused: the journal names another generation",
            ));
        }
        {
            let record = self
                .read_record(agent_name)
                .or_else(|_| other.read_record(agent_name))?;
            if record.token != journal.token
                || (journal.workspace_move.is_none()
                    && record.pane_id.as_deref() != Some(journal.pane_id.as_str()))
            {
                return Err(refused(
                    "transfer refused: the live record isn't the journal's agent",
                ));
            }
            match &journal.workspace_move {
                // Herdr may be on either side of the move, and the
                // state derivation proves the pane, session, and harness
                // pin where they stand. A policy removed mid-journal
                // still finishes to the exact workspace the journal
                // names, as a pending standalone move does; a policy
                // that now names another label refuses, since the
                // destination wouldn't drain where this would land.
                Some(plan) => {
                    let _ = self.transfer_move_state(&journal, &record)?;
                    if let Some(policy) = other.project_workspace()? {
                        if policy != plan.destination_label {
                            return Err(refused(format!(
                                "transfer journal {} for {agent_name:?} stands: the \
                                 destination workspace policy changed from {:?} to \
                                 {policy:?}, so the workspace move and the registry \
                                 flip are still owed together; restore the policy \
                                 or settle the promotion by hand, then rerun the \
                                 same command",
                                journal.transfer_id, plan.destination_label
                            )));
                        }
                    }
                }
                None => {
                    let info = self.checked(&record)?;
                    if let Some(policy) = other.project_workspace()? {
                        if self.client.workspace_label(&info.workspace_id)? != policy {
                            return Err(refused(
                                "transfer refused: the destination workspace policy changed",
                            ));
                        }
                    }
                }
            }
            let _ = profile_check(
                &record,
                Path::new(&source.path),
                Path::new(&destination.path),
            )?;
            for registry in [Path::new(&source.path), Path::new(&destination.path)] {
                let queue = crate::landing_queue::load(&crate::landing_queue::path(registry))?;
                if queue.holds.iter().any(|hold| {
                    hold.released_at.is_none()
                        && (hold.name == agent_name || hold.after == agent_name)
                }) {
                    return Err(refused("transfer refused: an active landing hold appeared"));
                }
            }
            let snapshot = other.direct_snapshot()?;
            if !snapshot.unreadable.is_empty() {
                return Err(refused(
                    "transfer refused: unreadable destination records appeared",
                ));
            }
            if journal.as_coordinator
                && snapshot.designated.as_deref() != journal.previous_coordinator.as_deref()
                && snapshot.designated.as_deref() != Some(agent_name)
            {
                return Err(refused(
                    "transfer refused: the destination designation changed",
                ));
            }
            for neighbor in snapshot
                .records
                .iter()
                .filter(|held| held.name != agent_name)
            {
                if neighbor.pane_id.as_deref() == Some(journal.pane_id.as_str())
                    || neighbor.answers_to(&journal.token)
                {
                    return Err(refused(
                        "transfer refused: a destination neighbor now claims the pane or token",
                    ));
                }
            }
        }
        TRANSFER_IN_PROGRESS.with(|at| *at.borrow_mut() = Some(journal.transfer_id.clone()));
        let result = self.execute_transfer(&journal, &other);
        TRANSFER_IN_PROGRESS.with(|at| *at.borrow_mut() = None);
        drop(pane_lock);
        drop(queue_locks);
        drop(digest_lock);
        drop(identity);
        drop(lifecycle);
        drop(binding);
        result
    }
}
