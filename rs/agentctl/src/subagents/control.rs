//! Who controls whom in one registry: the registry's coordinator designation, and each agent's
//! `created_by` and `managed_by` edges.
//!
//! Control is a tree. The designated coordinator is its root; an agent whose `managed_by` names
//! another live agent of the registry hangs under it, at any depth, so a lieutenant that manages
//! its own workers is an ordinary interior node. An agent with no usable `managed_by` hangs
//! under the root. `created_by` is provenance only and never decides control.
//!
//! Edges name an agent generation by token, not by name: a renamed agent keeps its token, and a
//! revived one lists its earlier tokens in `former_tokens`, so an edge survives both. A token no
//! record answers to (the agent was stopped, or its name reused) is a stale edge, which control
//! decisions skip.

use agent_queue::identity::Ancestry;

use super::*;

/// The registry file holding the coordinator designation.
pub(crate) const DESIGNATION_FILE: &str = "coordinator.json";
/// Schema of [`DESIGNATION_FILE`].
pub(crate) const DESIGNATION_SCHEMA: &str = "agentctl-coordinator/v1";
const DESIGNATION_LOCK: &str = ".coordinator.lock";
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
pub(crate) const VIEWER_GRACE_SECONDS: f64 = 60.0;
/// A one-line description of what the agent is for (#1342 agent-purpose-line):
/// display-only metadata recorded at start. Unlike `goal` it is never sent to
/// the harness as an instruction.
pub(crate) const PURPOSE: &str = "purpose";
/// Team-mode roles this agent holds (#2923): a JSON array drawn from
/// `liaison`, `coordinator`, `worker`. A who-am-i record field only; no
/// command enforces it, and one agent may hold both liaison and coordinator.
pub(crate) const TEAM_ROLES: &str = "team_roles";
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
fn cleaned_purpose(text: &str) -> Option<String> {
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
/// Deepest `managed_by` chain followed before a chain is treated as a cycle.
const MAX_DEPTH: usize = 64;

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
        let mut current = agent.to_owned();
        for _ in 0..MAX_DEPTH {
            match records.get(&current).and_then(|(_, parent)| parent.clone()) {
                Some(parent) if parent != current => current = parent,
                _ => break,
            }
        }
        current
    };
    let mut flags = Vec::new();
    for (_, document) in declarations_naming(teams_state, registry) {
        let team = document
            .get("team")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_owned();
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

/// The agent names `restore.json` lists as desired state, or none when it cannot be read.
pub(crate) fn restore_agent_names(registry: &Path) -> BTreeSet<String> {
    let Ok(text) = fs::read_to_string(registry.join("restore.json")) else {
        return BTreeSet::new();
    };
    let Ok(document) = serde_json::from_str::<Value>(&text) else {
        return BTreeSet::new();
    };
    document
        .get("agents")
        .and_then(Value::as_array)
        .map(|agents| {
            agents
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

impl AgentRecord {
    /// The edge stored under `key`, from the flat record or a nested row's extensions. A value
    /// that is not a well-formed edge reads as absent.
    pub(super) fn edge(&self, key: &str) -> Option<Edge> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(key),
            None => self.extra.get(key),
        }?;
        serde_json::from_value::<Edge>(value.clone())
            .ok()
            .filter(|edge| name(&edge.agent).is_ok() && !edge.token.is_empty())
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

    /// The team-mode roles recorded for this agent (#2923), in stored
    /// order; empty when none are recorded. Unknown names a newer build
    /// wrote are kept as stored, so display never silently drops them.
    pub(super) fn team_roles(&self) -> Vec<String> {
        let value = match &self.nested {
            Some(nested) => nested.extensions().get(TEAM_ROLES),
            None => self.extra.get(TEAM_ROLES),
        };
        value
            .and_then(Value::as_array)
            .map(|roles| {
                roles
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Record this agent's team-mode roles, or clear them; a record with
    /// no roles carries no field. Display-only: nothing here prompts the
    /// agent, and no command enforces a role.
    pub(super) fn set_team_roles(&mut self, roles: &[String]) {
        match &mut self.nested {
            Some(nested) => {
                let map = nested.extensions_mut();
                if roles.is_empty() {
                    map.remove(TEAM_ROLES);
                } else {
                    map.insert(TEAM_ROLES.to_owned(), json!(roles));
                }
            }
            None => {
                if roles.is_empty() {
                    self.extra.remove(TEAM_ROLES);
                } else {
                    self.extra.insert(TEAM_ROLES.to_owned(), json!(roles));
                }
            }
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

    /// Tokens of this agent's earlier generations, newest last.
    pub(super) fn former_tokens(&self) -> Vec<String> {
        self.extra
            .get(FORMER_TOKENS)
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
    }

    /// Whether this record is the generation `token` names, or a revival of it.
    pub(super) fn answers_to(&self, token: &str) -> bool {
        self.token == token || self.former_tokens().iter().any(|former| former == token)
    }

    /// The pinned process whose descendants act for this agent: its harness, else the runtime
    /// process a pane adapter pins.
    fn acting_process(&self) -> Option<&CustomProcessIdentity> {
        self.harness_identity
            .as_ref()
            .or(self.custom_process_identity.as_ref())
            .filter(|identity| identity.valid())
    }
}

/// How one agent's recorded manager resolves, for the team-mode health
/// duty's orphan rule (#2923).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TeamManagerState {
    /// A live record of this registry answers to the edge.
    Resolved(String),
    /// No `managed_by` edge is recorded.
    NoEdge,
    /// The edge names a record that exists but is not reachable (stopped,
    /// archived, or launch-failed).
    ManagerStopped(String),
    /// The edge's token no record answers to.
    StaleEdge,
    /// The edge names another registry, which this registry cannot resolve.
    CrossRegistry { agent: String, registry: String },
}

/// One agent as the team-mode health duty sees it (#2923).
#[derive(Clone, Debug)]
pub(crate) struct TeamAgentSnapshot {
    pub name: String,
    pub lifecycle: String,
    pub reachable: bool,
    pub paused: bool,
    pub standing: bool,
    pub manager_state: TeamManagerState,
    pub team_roles: Vec<String>,
    /// Proved process death: `Some(true)` gone, `Some(false)` live,
    /// `None` unable (no pinned process, or its liveness unknown).
    pub dead: Option<bool>,
    pub dead_evidence: String,
    /// Newest activity evidence as `(unix time, source)`.
    pub last_activity: Option<(f64, String)>,
    /// The record's pane, workspace, terminal, and viewer tab, for the
    /// duty's unregistered-tab scan.
    pub pane_id: Option<String>,
    pub workspace_id: Option<String>,
    pub terminal_id: Option<String>,
    pub viewer_tab_id: Option<String>,
}

/// The registry as the team-mode health duty sees it (#2923).
#[derive(Clone, Debug)]
pub(crate) struct TeamSnapshot {
    pub agents: Vec<TeamAgentSnapshot>,
    pub designated: Option<String>,
    /// Every registered name produced a readable record. Orphan, missing-row
    /// and over-cap findings require a complete census (#2807 rule).
    pub census_complete: bool,
    pub registered: usize,
    pub readable: usize,
}

/// One agent as control decisions see it.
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
    /// Whether the agent can take a notice: its record says running or starting and its
    /// harness was reachable when last probed.
    pub(crate) reachable: bool,
}

impl ControlNode {
    fn answers_to(&self, token: &str) -> bool {
        self.token == token || self.former_tokens.iter().any(|former| former == token)
    }
}

/// The node `edge` names among `nodes`, when the edge belongs to `registry`.
fn resolve<'n>(nodes: &'n [ControlNode], registry: &Path, edge: &Edge) -> Option<&'n ControlNode> {
    if Path::new(&edge.registry) != registry {
        return None;
    }
    nodes
        .iter()
        .find(|node| node.name == edge.agent && node.answers_to(&edge.token))
        .or_else(|| nodes.iter().find(|node| node.answers_to(&edge.token)))
}

/// Whom to tell about `agent`: the nearest reachable agent up its `managed_by` chain, else the
/// designated coordinator, else `None`. Never the agent itself, and a cycle ends the walk.
pub(crate) fn controller_of(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    agent: &str,
) -> Option<String> {
    let mut seen = BTreeSet::from([agent.to_owned()]);
    let mut current = nodes.iter().find(|node| node.name == agent)?;
    for _ in 0..MAX_DEPTH {
        let Some(manager) = current
            .managed_by
            .as_ref()
            .and_then(|edge| resolve(nodes, registry, edge))
        else {
            break;
        };
        if !seen.insert(manager.name.clone()) {
            break;
        }
        if manager.reachable {
            return Some(manager.name.clone());
        }
        current = manager;
    }
    designated
        .filter(|designated| *designated != agent)
        .map(str::to_owned)
}

/// The parent of `node` in the tree, by its `managed_by` edge only.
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

/// The `managed_by` chain above `agent`, nearest first: its direct manager,
/// then that agent's manager, and so on. Cycle-safe and depth-bounded; an
/// edge no live node answers to ends the chain.
pub(crate) fn manager_chain(nodes: &[ControlNode], registry: &Path, agent: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::from([agent.to_owned()]);
    let mut current = nodes.iter().find(|node| node.name == agent);
    for _ in 0..MAX_DEPTH {
        let Some(node) = current else { break };
        let Some(parent) = tree_parent(nodes, registry, node) else {
            break;
        };
        if !seen.insert(parent.name.clone()) {
            break;
        }
        chain.push(parent.name.clone());
        current = Some(parent);
    }
    chain
}

/// The direct children of `agent`: every node whose resolved `managed_by`
/// parent is `agent`, in name order. `live_only` keeps only reachable nodes
/// (running or starting), as `--to-children` delivers to.
pub(crate) fn direct_children(
    nodes: &[ControlNode],
    registry: &Path,
    agent: &str,
    live_only: bool,
) -> Vec<String> {
    let mut children: Vec<String> = nodes
        .iter()
        .filter(|node| node.name != agent)
        .filter(|node| !live_only || node.reachable)
        .filter(|node| {
            tree_parent(nodes, registry, node).is_some_and(|parent| parent.name == agent)
        })
        .map(|node| node.name.clone())
        .collect();
    children.sort();
    children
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
    sender: &str,
    target: &str,
) -> Option<String> {
    if sender == target {
        return None;
    }
    // Up: the target among the sender's managers.
    let up = manager_chain(nodes, registry, sender);
    if let Some(position) = up.iter().position(|name| name == target) {
        if position == 0 {
            return None; // The direct manager: ordinary.
        }
        let via = up[..position].join(" -> ");
        return Some(format!("{sender} -> {target} via {via}"));
    }
    // Down: the sender among the target's managers.
    let down = manager_chain(nodes, registry, target);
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

/// Order `names` so every agent comes after the agents above it in the control tree: the
/// designated coordinator first, then by depth, then by name.
pub(crate) fn tree_order(
    nodes: &[ControlNode],
    registry: &Path,
    designated: Option<&str>,
    names: &[String],
) -> Vec<String> {
    let depth = |name: &str| -> usize {
        if Some(name) == designated {
            return 0;
        }
        let mut seen = BTreeSet::new();
        let mut depth = 1;
        let mut current = nodes.iter().find(|node| node.name == name);
        while let Some(node) = current {
            if !seen.insert(node.name.clone()) || depth > MAX_DEPTH {
                break;
            }
            match tree_parent(nodes, registry, node) {
                Some(parent) if Some(parent.name.as_str()) != designated => {
                    depth += 1;
                    current = Some(parent);
                }
                _ => break,
            }
        }
        depth
    };
    let mut ordered: Vec<(usize, String)> = names
        .iter()
        .map(|name| (depth(name), name.clone()))
        .collect();
    ordered.sort();
    ordered.into_iter().map(|(_, name)| name).collect()
}

/// Every agent managed, at any depth, by `caller`, workers first (deepest
/// first, then name). The caller itself is never included (R2 team restart).
pub(crate) fn descendants(nodes: &[ControlNode], registry: &Path, caller: &str) -> Vec<String> {
    let depth_below = |name: &str| -> Option<usize> {
        let mut depth = 0;
        let mut seen = BTreeSet::new();
        let mut current = nodes.iter().find(|node| node.name == name)?;
        while current.name != caller {
            if !seen.insert(current.name.clone()) || depth > MAX_DEPTH {
                return None;
            }
            depth += 1;
            current = tree_parent(nodes, registry, current)?;
        }
        (name != caller).then_some(depth)
    };
    let mut found: Vec<(usize, String)> = nodes
        .iter()
        .filter_map(|node| depth_below(&node.name).map(|depth| (depth, node.name.clone())))
        .collect();
    found.sort_by(|(left_depth, left), (right_depth, right)| {
        right_depth.cmp(left_depth).then_with(|| left.cmp(right))
    });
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
    if designation.schema != DESIGNATION_SCHEMA || name(&designation.name).is_err() {
        return Err(fail(format!(
            "invalid {}: schema must be {DESIGNATION_SCHEMA} and name an agent",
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

/// Whether one foreground `argv` is a live viewer of `agent_name` in
/// `registry` (#2214): its console, or its follow tail.
fn argv_is_viewer_for(argv: &[String], agent_name: &str, registry: &Path) -> bool {
    argv_is_console_for(argv, agent_name, registry)
        || argv_is_follow_tail_for(argv, agent_name, registry)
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
    /// Nothing could prove the state either way, with the reason.
    Unproven(String),
    /// The record names no viewer tab.
    NoViewer,
}

/// How a viewer recreation acted (#2214): see
/// [`ManagedAgents::recreate_headless_viewer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ViewerRecreation {
    /// The viewer was already live; nothing was touched.
    AlreadyLive,
    /// The console was started in the recorded tab's own idle pane.
    InRecordedTab,
    /// The ensure path created (and recorded) a fresh console tab.
    EnsuredNew,
    /// The ensure path kept the recorded tab as the viewer.
    EnsuredExisting,
}

/// Which stage a console-tab ensure failed at (#1973): only a failure to
/// create the tab in a workspace at all may fall back to another workspace.
enum EnsureError {
    /// Any failure; the caller reports it and may retry the same way.
    Failed(AgentError),
    /// `create_tab_with_pane` itself failed in the attempted workspace.
    CreationFailed(AgentError),
}

impl From<AgentError> for EnsureError {
    fn from(error: AgentError) -> Self {
        Self::Failed(error)
    }
}

impl From<crate::error::AdapterError> for EnsureError {
    fn from(error: crate::error::AdapterError) -> Self {
        Self::Failed(error.into())
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Every record of the registry this build can read, by name.
    fn readable_records(&self) -> Result<Vec<AgentRecord>> {
        if !self.registry.exists() {
            return Ok(Vec::new());
        }
        let names = self.registered_names()?;
        Ok(names
            .iter()
            .filter_map(|name| self.read_record(name).ok())
            .collect())
    }

    /// The registry's canonical path, as edges record it.
    fn registry_text(&self) -> String {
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
        let ancestry = self.caller_ancestry()?;
        let records = self.readable_records().ok()?;
        let anchored: Vec<(&AgentRecord, &CustomProcessIdentity)> = records
            .iter()
            .filter_map(|record| record.acting_process().map(|identity| (record, identity)))
            .collect();
        let (index, _) = ancestry.nearest(anchored.iter().map(|(_, identity)| *identity))?;
        let record = anchored[index].0;
        Some(Edge {
            unknown: Default::default(),
            agent: record.name.clone(),
            registry: self.registry_text(),
            token: record.token.clone(),
            proof: PROOF_ANCESTRY.to_owned(),
        })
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
                        .any(|edge| edge.token == token)
                })
            })
    }

    /// The edges a new record gets from its creator, unless `record_edges` is off.
    pub(super) fn creation_edges(&self, record: &mut AgentRecord, record_edges: bool) {
        if !record_edges {
            return;
        }
        if let Some(edge) = self.caller_edge() {
            record.set_edge(CREATED_BY, Some(&edge));
            record.set_edge(MANAGED_BY, Some(&edge));
        }
    }

    fn control_nodes(records: &[AgentRecord]) -> Vec<ControlNode> {
        records
            .iter()
            .map(|record| ControlNode {
                name: record.name.clone(),
                token: record.token.clone(),
                former_tokens: record.former_tokens(),
                managed_by: record.edge(MANAGED_BY),
                reachable: matches!(record.lifecycle.as_str(), "running" | "starting"),
            })
            .collect()
    }

    /// The designation and the record it names now, found by token so a rename or revive keeps
    /// it.
    fn designated_record(
        &self,
        records: &[AgentRecord],
    ) -> Result<Option<(Designation, Option<AgentRecord>)>> {
        let Some(designation) = read_designation(&self.registry)? else {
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

    /// Whom `send --to-manager` delivers to for the proved caller `caller`
    /// (#1904): its recorded direct manager when a live record of this
    /// registry answers to the edge, else the designated coordinator, with
    /// the second element saying the header must record the fallback. With
    /// neither, refused.
    pub(crate) fn manager_target(&self, caller: &str) -> Result<(String, bool)> {
        let (nodes, designated, registry) = self.control_view()?;
        let chain = manager_chain(&nodes, &registry, caller);
        if let Some(manager) = chain.first() {
            return Ok((manager.clone(), false));
        }
        match designated {
            Some(coordinator) if coordinator != caller => Ok((coordinator, true)),
            _ => Err(fail(format!(
                "agent {caller:?} has no manager recorded and this registry designates no \
                 coordinator; name the recipient, or record a manager with `agentctl manage`"
            ))),
        }
    }

    /// The live direct children of the proved caller `caller`, for
    /// `send --to-children` (#1904), in name order.
    pub(crate) fn live_children(&self, caller: &str) -> Result<Vec<String>> {
        let (nodes, _, registry) = self.control_view()?;
        Ok(direct_children(&nodes, &registry, caller, true))
    }

    /// Whether `target` answers to `ancestor` through recorded managed_by
    /// edges, at any depth (#2322): the coordinator-lean hook's test for "one
    /// of your lanes". Unreadable records answer no.
    pub(crate) fn manages(&self, ancestor: &str, target: &str) -> bool {
        let Ok((nodes, _, registry)) = self.control_view() else {
            return false;
        };
        target != ancestor
            && manager_chain(&nodes, &registry, target)
                .iter()
                .any(|manager| manager == ancestor)
    }

    /// Whom `agent` reports to through its recorded `managed_by` edge,
    /// resolved to a live record of this registry; `None` when it has no
    /// usable recorded manager (the tree's coordinator fallback is a
    /// display rule, not a manager).
    pub(crate) fn resolved_manager(&self, agent: &str) -> Option<String> {
        let (nodes, _, registry) = self.control_view().ok()?;
        manager_chain(&nodes, &registry, agent).first().cloned()
    }

    /// One agent as the team-mode health duty sees it (#2923): tree facts
    /// plus proved process and activity evidence.
    pub(crate) fn team_snapshot(&self) -> Result<TeamSnapshot> {
        let names = self.registered_names()?;
        let records = self.readable_records()?;
        let census_complete = names.len() == records.len();
        let nodes = Self::control_nodes(&records);
        let designated = self
            .designated_record(&records)?
            .and_then(|(_, record)| record.map(|record| record.name));
        let registry_text = self.registry_text();
        let registry = PathBuf::from(&registry_text);
        let mut agents = Vec::new();
        for node in &nodes {
            let record = records.iter().find(|record| record.name == node.name);
            let manager = tree_parent(&nodes, &registry, node).map(|parent| parent.name.clone());
            let edge = node.managed_by.clone();
            let manager_state = match (&edge, &manager) {
                (_, Some(parent)) => TeamManagerState::Resolved(parent.clone()),
                (None, None) => TeamManagerState::NoEdge,
                (Some(edge), None) if edge.registry != registry_text => {
                    TeamManagerState::CrossRegistry {
                        agent: edge.agent.clone(),
                        registry: edge.registry.clone(),
                    }
                }
                (Some(edge), None) => {
                    match records
                        .iter()
                        .find(|candidate| candidate.answers_to(&edge.token))
                    {
                        Some(stopped) => TeamManagerState::ManagerStopped(stopped.name.clone()),
                        None => TeamManagerState::StaleEdge,
                    }
                }
            };
            let (dead, dead_evidence) = match record.and_then(|record| record.acting_process()) {
                Some(identity) => match self.client.process_liveness(identity) {
                    ProcessLiveness::Dead => (
                        Some(true),
                        format!("pinned harness process {} is gone", identity.pid),
                    ),
                    ProcessLiveness::Alive => {
                        (Some(false), "pinned harness process is live".to_owned())
                    }
                    ProcessLiveness::Unknown => {
                        (None, "pinned harness process liveness unknown".to_owned())
                    }
                },
                None => (None, "no pinned harness process recorded".to_owned()),
            };
            let last_activity = record.and_then(|record| self.last_activity(record));
            agents.push(TeamAgentSnapshot {
                name: node.name.clone(),
                lifecycle: record
                    .map(|record| record.lifecycle.clone())
                    .unwrap_or_default(),
                reachable: node.reachable,
                paused: record.is_some_and(|record| record.paused),
                standing: record.is_some_and(|record| record.standing()),
                manager_state,
                team_roles: record.map(|record| record.team_roles()).unwrap_or_default(),
                dead,
                dead_evidence,
                last_activity,
                pane_id: record.and_then(|record| record.pane_id.clone()),
                workspace_id: record.and_then(|record| record.workspace_id.clone()),
                terminal_id: record.and_then(|record| record.terminal_id.clone()),
                viewer_tab_id: record.and_then(|record| record.viewer_tab()),
            });
        }
        Ok(TeamSnapshot {
            agents,
            designated,
            census_complete,
            registered: names.len(),
            readable: records.len(),
        })
    }

    /// The newest activity evidence for one record: its record file, the
    /// newest prompt it processed, or its declared progress file, whichever
    /// is newest. `None` when no evidence exists (idle is then unable,
    /// never guessed).
    fn last_activity(&self, record: &AgentRecord) -> Option<(f64, String)> {
        let mut best: Option<(f64, String)> = None;
        let mut consider = |when: f64, source: &str| {
            if best.as_ref().is_none_or(|(known, _)| when > *known) {
                best = Some((when, source.to_owned()));
            }
        };
        let record_path = self
            .directory(&record.name)
            .ok()
            .map(|directory| directory.join("agent.json"));
        if let Some(metadata) = record_path
            .as_deref()
            .and_then(|path| fs::metadata(path).ok())
        {
            if let Ok(modified) = metadata.modified() {
                if let Ok(elapsed) = modified.duration_since(std::time::UNIX_EPOCH) {
                    consider(elapsed.as_secs_f64(), "record file");
                }
            }
        }
        if let Ok(queue) = self.queue(&record.name) {
            let processed = queue.join(agent_queue::queue::PROCESSED);
            if let Ok(entries) = fs::read_dir(&processed) {
                for entry in entries.flatten() {
                    if let Ok(metadata) = entry.metadata() {
                        if let Ok(modified) = metadata.modified() {
                            if let Ok(elapsed) = modified.duration_since(std::time::UNIX_EPOCH) {
                                consider(elapsed.as_secs_f64(), "processed prompt");
                            }
                        }
                    }
                }
            }
        }
        if let Ok(Some(progress)) = crate::progress_metric::load(&self.registry, &record.name) {
            if let Some(file) = progress.file.as_deref() {
                let file = if file.is_absolute() {
                    file.to_owned()
                } else {
                    Path::new(&record.cwd).join(file)
                };
                if let Ok(metadata) = fs::metadata(&file) {
                    if let Ok(modified) = metadata.modified() {
                        if let Ok(elapsed) = modified.duration_since(std::time::UNIX_EPOCH) {
                            consider(elapsed.as_secs_f64(), "progress file");
                        }
                    }
                }
            }
        }
        best
    }

    /// How many direct children `agent` has in this registry, for the
    /// `children_count` of `list` and `status` rows (#1904).
    pub(crate) fn children_count(&self, agent: &str) -> usize {
        let Ok((nodes, _, registry)) = self.control_view() else {
            return 0;
        };
        direct_children(&nodes, &registry, agent, false).len()
    }

    /// Every agent's direct-children count from ONE control view, for a
    /// fleet listing (#2573 agentctl-list-fast): the per-agent
    /// [`Self::children_count`] re-read every record per agent, which made
    /// `list` quadratic in the registry size. An unreadable registry
    /// answers no counts, exactly as the per-agent call answers 0.
    pub(crate) fn children_counts(&self) -> BTreeMap<String, usize> {
        let Ok((nodes, _, registry)) = self.control_view() else {
            return BTreeMap::new();
        };
        nodes
            .iter()
            .map(|node| {
                (
                    node.name.clone(),
                    direct_children(&nodes, &registry, &node.name, false).len(),
                )
            })
            .collect()
    }

    /// The skip-level header value for a send from registered agent `sender`
    /// to `target` (#1904), computed from the current records; `None` when
    /// the send is direct, peer or unrelated, or either name is unknown.
    pub(crate) fn skip_level_for(&self, sender: &str, target: &str) -> Option<String> {
        let (nodes, _, registry) = self.control_view().ok()?;
        skip_level_value(&nodes, &registry, sender, target)
    }

    /// What control decisions read: every readable record as a node, the designated
    /// coordinator's current name, and the registry path edges must name to count.
    pub(crate) fn control_view(&self) -> Result<(Vec<ControlNode>, Option<String>, PathBuf)> {
        let records = self.readable_records()?;
        let designated = self
            .designated_record(&records)?
            .and_then(|(_, record)| record.map(|record| record.name));
        Ok((
            Self::control_nodes(&records),
            designated,
            PathBuf::from(self.registry_text()),
        ))
    }

    fn designation_lock(&self) -> Result<File> {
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
        new: &str,
    ) -> Value {
        let registry = self.registry_text();
        let new_identity = self
            .load(new)
            .ok()
            .and_then(|record| record.acting_process().cloned());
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

    /// Designate the registered agent `agent_name` as this registry's coordinator.
    pub fn coordinator_set(&self, agent_name: &str) -> Result<Value> {
        self.coordinator_set_in(agent_name, &agent_teams_state_dir())
    }

    /// [`Self::coordinator_set`], fixing the agent-teams declarations under `teams_state`.
    pub(crate) fn coordinator_set_in(&self, agent_name: &str, teams_state: &Path) -> Result<Value> {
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
        let record = self.load(agent_name)?;
        // Never designate a target that never started (#747): a half-failed handover
        // would strand inter-team delivery on a launch_failed record. A running record
        // whose harness died stays designatable: the designation follows its revive.
        if record.lifecycle == "launch_failed" {
            return Err(fail(format!(
                "coordinator target {agent_name:?} is not alive (lifecycle {}); start or revive it first",
                record.lifecycle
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
        let mut report = self.coordinator_show()?;
        report["team_declarations"] = self.team_declarations_handover(
            teams_state,
            old.as_deref(),
            old_identity,
            &record.name,
        );
        report["host_index"] = match self.host_index_refresh() {
            Ok(path) => json!({"registered": true, "path": path.to_string_lossy()}),
            Err(error) => json!({"registered": false, "error": error.to_string()}),
        };
        Ok(report)
    }

    /// Move `agent_name`'s Herdr tab to the front of its workspace when it is a coordinator
    /// (#849 coordinator-tab-first): the designated coordinator, or an agent launched with a
    /// coordinator profile ([`crate::tab_order::is_coordinator_profile`]). Coordinators already at
    /// the front keep their order. Best-effort: with no Herdr socket nothing happens, and a failed
    /// move is reported on standard error and never fails the command that asked for it.
    /// `socket` is the Herdr socket to use ([`crate::tab_order::socket_for`]); `None` does nothing.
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
    /// tab moved to, or `None` when it is no coordinator, has no tab, or was already in place.
    pub(crate) fn bring_coordinator_tab_forward_through(
        &self,
        agent_name: &str,
        socket: &Path,
    ) -> std::result::Result<Option<usize>, String> {
        let records = self.readable_records().map_err(|error| error.to_string())?;
        let designated = self.designated_coordinator().ok().flatten();
        let is_coordinator = |record: &AgentRecord| {
            designated.as_deref() == Some(record.name.as_str())
                || crate::tab_order::is_coordinator_profile(record.profile.as_deref())
        };
        let Some(record) = records.iter().find(|record| record.name == agent_name) else {
            return Ok(None);
        };
        if !is_coordinator(record) || record.is_cloud() {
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
        let others = records
            .iter()
            .filter(|other| other.name != agent_name && is_coordinator(other))
            .filter(|other| other.workspace_id.as_deref() == Some(workspace))
            .filter_map(|other| other.tab_id.clone().or_else(|| other.viewer_tab()))
            .collect();
        crate::tab_order::bring_forward(socket, workspace, tab, &others)
    }

    /// Atomic coordinator handover (#747): verify the new coordinator is alive (reviving
    /// its record first when it is dead), designate it, and only then stop the old one.
    /// Any failure before designation leaves the old coordinator running and designated.
    pub fn handover(&self, old_name: &str, new_name: &str) -> Result<Value> {
        if old_name == new_name {
            return Err(fail("handover needs two different agent names"));
        }
        let record = self.load(new_name)?;
        let alive = record.lifecycle != "launch_failed"
            && record
                .harness_anchor()
                .or(record.custom_process_identity.as_ref())
                .is_none_or(|identity| {
                    self.client.process_liveness(identity) != ProcessLiveness::Dead
                });
        let revived = if alive {
            false
        } else {
            self.revive(new_name, false, None, std::time::Duration::from_secs(30))?;
            true
        };
        let designation = self.coordinator_set(new_name)?;
        let stopped = self.stop(old_name)?;
        Ok(json!({
            "old": old_name,
            "new": new_name,
            "revived_new": revived,
            "designation": designation,
            "stopped": stopped,
        }))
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
            "schema": "agentctl-coordinator-index/v1",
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
        let directory = host_index_dir();
        agent::create_private_directory(&directory, "coordinator index", true, true)
            .map_err(|error| error.to_string())?;
        let path = host_index_path(&directory, &registry);
        agent::atomic_json(&path, &entry).map_err(|error| error.to_string())?;
        Ok(path)
    }

    /// Drop this registry's host-index entry, if any.
    pub(crate) fn host_index_remove(&self) {
        let path = host_index_path(&host_index_dir(), &self.registry_text());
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
            let registry = self.registry_text();
            let mut nodes = Self::control_nodes(&self.readable_records()?);
            if let Some(node) = nodes.iter_mut().find(|node| node.name == record.name) {
                node.managed_by = Some(edge.clone());
            }
            let mut current = nodes.iter().find(|node| node.name == record.name);
            let mut seen = BTreeSet::new();
            while let Some(node) = current {
                if !seen.insert(node.name.clone()) {
                    return Err(fail(format!(
                        "making {:?} the manager of {agent_name:?} would make a cycle",
                        edge.agent
                    )));
                }
                current = tree_parent(&nodes, Path::new(&registry), node);
            }
        }
        let previous = record.edge(MANAGED_BY);
        record.set_edge(MANAGED_BY, edge.as_ref());
        self.save(&record)?;
        Ok(json!({
            "name": record.name,
            "token": record.token,
            "managed_by": edge,
            "previous": previous,
        }))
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
        if tab.is_some() {
            record.set_viewer_kind(kind);
        }
        if previous != tab || kind.is_some() {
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

    /// The ONE viewer path every headless start goes through (#1973, #1879, #1793):
    /// ensure `agent_name` has a Herdr tab running `agentctl console NAME` in
    /// `workspace`, recorded as its `viewer_tab_id` with kind `console`, and return
    /// that tab. Idempotent: a live console (recorded kind is not `tail`, its tab
    /// holds a live pane, and that pane is not a bare shell) is left untouched; a
    /// missing, dead, blank-shell or tail viewer is replaced by a fresh console tab.
    /// The viewer is a pure client over the control socket; the agent's process is
    /// never touched, so losing Herdr loses only the view. A Herdr failure is an
    /// error the caller may retry, never a reason to fail the agent itself.
    pub fn ensure_headless_viewer(&self, agent_name: &str, workspace: &str) -> Result<String> {
        self.ensure_headless_viewer_inner(agent_name, workspace, true)
            .map_err(|error| match error {
                EnsureError::Failed(error) | EnsureError::CreationFailed(error) => error,
            })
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
        self.ensure_headless_viewer_inner(agent_name, workspace, allow_close)
            .map_err(|error| match error {
                EnsureError::Failed(error) | EnsureError::CreationFailed(error) => error,
            })
    }

    fn ensure_headless_viewer_inner(
        &self,
        agent_name: &str,
        workspace: &str,
        allow_close: bool,
    ) -> std::result::Result<String, EnsureError> {
        // Inspect OUTSIDE the record lock (Herdr calls can be slow); the lock is
        // taken only to re-check and record, so a wrapper hook is never starved.
        let snapshot = self.load(agent_name)?;
        let recorded = snapshot.viewer_tab();
        if let Some(tab) = recorded.as_deref() {
            let panes = self.client.panes()?;
            let tab_panes: Vec<&crate::client::Pane> =
                panes.iter().filter(|pane| pane.tab_id == tab).collect();
            if let Some(pane) = tab_panes.first() {
                let stale_tail = snapshot.viewer_kind().as_deref() == Some("tail");
                // Ownership proof: the tab carries this agent's name. A recycled
                // tab id after a reboot (another agent's shell, the coordinator's
                // tab) does not, and is never closed or claimed as the viewer.
                let ours = self
                    .client
                    .tab_label(tab)
                    .is_ok_and(|label| label == agent_name);
                let young = snapshot.viewer_created_at().is_some_and(|at| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .is_ok_and(|now| now.as_secs_f64() - at < VIEWER_GRACE_SECONDS)
                });
                // An unreadable idle-shell proof leaves the viewer alone: never
                // close a tab on unknown state. A just-created tab is never blank.
                let blank = !young
                    && self
                        .client
                        .pane_is_idle_shell(&pane.pane_id)
                        .unwrap_or(false);
                // A readable foreground that is provably not this agent's
                // viewer (another agent's console, an unrelated program)
                // is not live either (#2214): the tab is left open but a
                // fresh console is created and recorded below. An empty or
                // unreadable foreground proves nothing and keeps the
                // label-based verdict above.
                let foreground_is_foreign = !stale_tail
                    && matches!(
                        self.client.pane_foreground_argv(&pane.pane_id),
                        Ok(argv)
                            if !argv.is_empty()
                                && !argv.iter().any(|argv| {
                                    argv_is_viewer_for(argv, agent_name, &self.registry)
                                })
                    );
                if !stale_tail && !blank && ours && !foreground_is_foreign {
                    return Ok(tab.to_owned());
                }
                if !stale_tail && !blank && !ours && self.client.tab_label(tab).is_err() {
                    // Label unreadable: state unknown, leave the viewer alone.
                    return Ok(tab.to_owned());
                }
                // Replace: close ONLY a proven-ours, single-pane tab whose pane is
                // an idle shell, or (for a recorded tail viewer) provably runs
                // `agentctl tail NAME` in its foreground. A label alone never
                // proves a tail tab: hygiene label-sync renames recorded viewer
                // tabs, so a recycled id holding a live program would otherwise
                // be renamed into looking ours and then closed. A multi-pane tab
                // (a split holding someone else's live pane) is never closed.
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
                    && tab_panes.len() == 1
                    && (idle || runs_tail)
                    && self.viewer_close_proven(agent_name, tab, &pane.pane_id, workspace);
                if closable {
                    self.client.close_tab(tab)?;
                }
            }
        }
        let (tab, pane) = self
            .client
            .create_tab_with_pane(workspace, agent_name, &snapshot.cwd, &[])
            .map_err(|error: crate::error::AdapterError| {
                EnsureError::CreationFailed(error.into())
            })?;
        // Anything that fails after the tab exists closes it again (it is ours,
        // single-pane, labelled for this agent), so a failed ensure never leaks
        // a tab the record does not name.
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
                Err(EnsureError::Failed(error))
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
        self.ensure_headless_console_tab_with_close(agent_name, true)
    }

    /// [`Self::ensure_headless_console_tab`], closing a replaced viewer tab only
    /// when `allow_close` (#2807 S17: restore passes its hygiene switches).
    pub(crate) fn ensure_headless_console_tab_with_close(
        &self,
        agent_name: &str,
        allow_close: bool,
    ) -> Result<String> {
        let record = self.load(agent_name)?;
        let workspace = record
            .viewer_tab()
            .and_then(|tab| tab.split(':').next().map(str::to_owned))
            .filter(|workspace| !workspace.is_empty())
            .or_else(|| self.viewer_workspace())
            .ok_or_else(|| {
                fail(format!(
                    "no Herdr workspace is known for the console tab of {agent_name:?}; \
                     start it from a Herdr pane or designate a coordinator first"
                ))
            })?;
        // A recorded workspace that no longer exists (reboot, workspace closed)
        // falls back to the currently resolved viewer workspace — but only when
        // creating the tab there failed at all; a later failure has already
        // closed the tab it created and is reported as-is (#1973).
        match self.ensure_headless_viewer_inner(agent_name, &workspace, allow_close) {
            Ok(tab) => Ok(tab),
            Err(EnsureError::CreationFailed(error)) => match self.viewer_workspace() {
                Some(fallback) if fallback != workspace => {
                    self.ensure_headless_viewer_with_close(agent_name, &fallback, allow_close)
                }
                _ => Err(error),
            },
            Err(EnsureError::Failed(error)) => Err(error),
        }
    }

    /// Prove the recorded viewer tab of a headless agent is live (#2214
    /// agentctl-restore-headless-viewer-tab), without touching anything:
    /// the tab exists and its pane provably runs `agentctl console NAME` or
    /// `agentctl tail NAME --follow` for this registry. An idle shell, a
    /// missing tab, or a viewer of a different agent is `Dead`; a state
    /// nothing can prove (unreadable foreground, a just-created viewer
    /// still starting) is `Unproven`, never a reason to touch the tab.
    pub(crate) fn headless_viewer_proof(
        &self,
        agent_name: &str,
    ) -> Result<(Option<String>, HeadlessViewerProof)> {
        let record = self.load(agent_name)?;
        let Some(tab) = record.viewer_tab() else {
            return Ok((None, HeadlessViewerProof::NoViewer));
        };
        let panes = self.client.panes()?;
        let Some(pane) = panes.iter().find(|pane| pane.tab_id == tab) else {
            return Ok((
                Some(tab.clone()),
                HeadlessViewerProof::Dead(format!("recorded viewer tab {tab} does not exist")),
            ));
        };
        let young = record.viewer_created_at().is_some_and(|at| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|now| now.as_secs_f64() - at < VIEWER_GRACE_SECONDS)
        });
        match self.client.pane_foreground_argv(&pane.pane_id) {
            Ok(argv)
                if argv
                    .iter()
                    .any(|argv| argv_is_viewer_for(argv, agent_name, &self.registry)) =>
            {
                Ok((Some(tab), HeadlessViewerProof::Live))
            }
            Ok(argv) if !argv.is_empty() => Ok((
                Some(tab.clone()),
                HeadlessViewerProof::Dead(format!(
                    "viewer tab {tab} does not run agentctl console {agent_name} or \
                     agentctl tail {agent_name} --follow for this registry"
                )),
            )),
            Ok(_) => match self.client.pane_is_idle_shell(&pane.pane_id) {
                Ok(true) if young => Ok((
                    Some(tab.clone()),
                    HeadlessViewerProof::Unproven(format!(
                        "viewer tab {tab} was just created and is still starting"
                    )),
                )),
                Ok(true) => Ok((
                    Some(tab.clone()),
                    HeadlessViewerProof::Dead(format!("viewer tab {tab} holds an idle shell")),
                )),
                Ok(false) => Ok((
                    Some(tab.clone()),
                    HeadlessViewerProof::Unproven(format!(
                        "viewer tab {tab} has no readable foreground process"
                    )),
                )),
                Err(error) => Ok((
                    Some(tab.clone()),
                    HeadlessViewerProof::Unproven(format!(
                        "viewer tab {tab} cannot be proved: {error}"
                    )),
                )),
            },
            Err(error) => Ok((
                Some(tab.clone()),
                HeadlessViewerProof::Unproven(format!(
                    "viewer tab {tab} cannot be proved: {error}"
                )),
            )),
        }
    }

    /// Recreate a headless agent's dead viewer (#2214), through the same
    /// ensure path as every headless start (#1973): an idle shell in the
    /// recorded tab is turned into the console in place (the record keeps
    /// naming that tab); any other dead state goes through
    /// [`Self::ensure_headless_console_tab`], which creates, replaces, or
    /// leaves a tab and records the outcome. A live viewer is returned
    /// untouched and an unproven one is an error: nothing is typed into a
    /// pane whose state is unknown, and no harness process is ever started
    /// or restarted here — the console is a pure client of the session.
    pub(crate) fn recreate_headless_viewer(
        &self,
        agent_name: &str,
        allow_close: bool,
    ) -> Result<(String, ViewerRecreation)> {
        let (recorded, proof) = self.headless_viewer_proof(agent_name)?;
        match proof {
            HeadlessViewerProof::Live => {
                Ok((recorded.unwrap_or_default(), ViewerRecreation::AlreadyLive))
            }
            HeadlessViewerProof::Unproven(reason) => Err(fail(reason)),
            HeadlessViewerProof::NoViewer => Err(fail(format!(
                "agent {agent_name:?} records no viewer tab to recreate"
            ))),
            HeadlessViewerProof::Dead(_) => {
                let tab = recorded.unwrap_or_default();
                // In place when the recorded tab is ours, holds exactly
                // one pane, and that pane is a proven idle shell: type the
                // console line into it, as an operator would by hand.
                let panes = self.client.panes()?;
                let tab_panes: Vec<&crate::client::Pane> =
                    panes.iter().filter(|pane| pane.tab_id == tab).collect();
                let ours = self
                    .client
                    .tab_label(&tab)
                    .is_ok_and(|label| label == agent_name);
                // Never type into a pane another record names (#2807 S15).
                if ours
                    && tab_panes.len() == 1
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
                            record.set_viewer_kind(Some("console"));
                            record.set_viewer_created_at(Some(
                                SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|now| now.as_secs_f64())
                                    .unwrap_or_default(),
                            ));
                            self.save(&record)?;
                        }
                        return Ok((tab, ViewerRecreation::InRecordedTab));
                    }
                }
                let ensured =
                    self.ensure_headless_console_tab_with_close(agent_name, allow_close)?;
                let how = if ensured == tab {
                    ViewerRecreation::EnsuredExisting
                } else {
                    ViewerRecreation::EnsuredNew
                };
                Ok((ensured, how))
            }
        }
    }

    /// One `headless_viewers` report row for restore (#2214): prove the
    /// recorded viewer of `agent_name`, and unless `dry_run`, recreate a
    /// dead one through [`Self::recreate_headless_viewer`]. `None` when
    /// the record names no viewer tab. States: `live`, `dead` (dry run
    /// only), `unproven` (dry run only), `recreated`, `failed` — a failed
    /// or unproven viewer is never touched, and no row ever starts or
    /// restarts a harness process.
    #[cfg(test)]
    pub(crate) fn restore_headless_viewer(&self, agent_name: &str, dry_run: bool) -> Option<Value> {
        self.restore_headless_viewer_with_close(agent_name, dry_run, true)
    }

    /// [`Self::restore_headless_viewer`], closing a replaced viewer tab only
    /// when `allow_close` (#2807 S17).
    pub(crate) fn restore_headless_viewer_with_close(
        &self,
        agent_name: &str,
        dry_run: bool,
        allow_close: bool,
    ) -> Option<Value> {
        let (tab, proof) = match self.headless_viewer_proof(agent_name) {
            Ok(found) => found,
            Err(error) => {
                return Some(json!({
                    "name": agent_name,
                    "state": if dry_run { "unproven" } else { "failed" },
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
                row["state"] = json!(if dry_run { "unproven" } else { "failed" });
                row["reason"] = json!(reason);
            }
            HeadlessViewerProof::Dead(reason) => {
                if dry_run {
                    row["state"] = json!("dead");
                    row["reason"] = json!(reason);
                } else {
                    match self.recreate_headless_viewer(agent_name, allow_close) {
                        Ok((now, how)) => {
                            row["viewer_tab_id"] = json!(now);
                            let proven = !matches!(how, ViewerRecreation::EnsuredExisting)
                                || matches!(
                                    self.headless_viewer_proof(agent_name),
                                    Ok((_, HeadlessViewerProof::Live))
                                );
                            if proven {
                                row["state"] = json!("recreated");
                            } else {
                                row["state"] = json!("failed");
                                row["reason"] = json!(reason);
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

    /// Write one daily report row for `report` (#2923), replacing that
    /// report's row for the date. The manager is `--manager` when named,
    /// else the proved caller when it manages the report, else the
    /// report's recorded manager, else the designated coordinator. A
    /// cover-write (the writer is not the manager) is recorded as such in
    /// `written_by`.
    #[allow(clippy::too_many_arguments)]
    pub fn report_write(
        &self,
        report: &str,
        state: &str,
        blocked_on: Option<String>,
        deliverables: Vec<String>,
        next_step: &str,
        goal: Option<String>,
        issues: Vec<String>,
        manager: Option<String>,
        date: Option<String>,
    ) -> Result<Value> {
        crate::team_mode::validate_report_state(state, blocked_on.as_deref()).map_err(fail)?;
        if next_step.trim().is_empty() {
            return Err(fail("a report row needs a next step (--next TEXT)"));
        }
        let record = self.load(report)?;
        let (nodes, designated, registry) = self.control_view()?;
        let caller = self.proved_caller().ok();
        let manager = match manager {
            Some(named) => {
                self.load(&named)?;
                named
            }
            None => {
                let recorded = manager_chain(&nodes, &registry, &record.name)
                    .first()
                    .cloned();
                match (caller.clone(), recorded, designated) {
                    (Some(writer), Some(recorded), _) if writer == recorded => recorded,
                    (_, Some(recorded), _) => recorded,
                    (Some(writer), None, _) if writer != record.name => writer,
                    (_, None, Some(coordinator)) if coordinator != record.name => coordinator,
                    _ => {
                        return Err(fail(format!(
                            "cannot tell who manages {report:?}: no recorded manager and \
                             no designated coordinator; name one with --manager NAME"
                        )));
                    }
                }
            }
        };
        let now = now_seconds();
        let date = match date {
            Some(date) if crate::team_mode::valid_report_date(&date) => date,
            Some(date) => {
                return Err(fail(format!(
                    "{date:?} is not a report day (YYYY-MM-DD, Eastern)"
                )));
            }
            None => crate::team_mode::et_date(now),
        };
        let row = json!({
            "schema": crate::team_mode::REPORT_SCHEMA,
            "date": date,
            "report": record.name,
            "manager": manager,
            "goal": goal.or_else(|| record.goal.clone()).unwrap_or_default(),
            "issues": issues,
            "state": state,
            "blocked_on": blocked_on,
            "deliverables": deliverables,
            "next_step": next_step,
            "written_at": crate::team_mode::format_unix_utc(now),
            "written_by": caller.unwrap_or_else(|| "operator".to_owned()),
        });
        let (path, replaced) = crate::team_mode::write_row(&self.registry, &row).map_err(fail)?;
        Ok(json!({
            "report": record.name,
            "date": date,
            "manager": manager,
            "state": state,
            "path": path.to_string_lossy(),
            "replaced": replaced,
        }))
    }

    /// One report day's rows, plus the live direct reports with no row once
    /// that day's due time (plus grace) has passed. Missing rows are judged
    /// by the current tree, so a report rehomed after its row was written
    /// is not reported missing.
    pub fn report_list(&self, date: Option<String>, manager: Option<String>) -> Result<Value> {
        let now = now_seconds();
        let date = match date {
            Some(date) if crate::team_mode::valid_report_date(&date) => date,
            Some(date) => {
                return Err(fail(format!(
                    "{date:?} is not a report day (YYYY-MM-DD, Eastern)"
                )));
            }
            None => crate::team_mode::et_date(now),
        };
        let (mut rows, errors) = crate::team_mode::read_rows(&self.registry, &date);
        if let Some(manager) = &manager {
            rows.retain(|row| row.get("manager").and_then(Value::as_str) == Some(manager.as_str()));
        }
        let team = crate::team_mode::load(&self.registry);
        let due = crate::team_mode::et_due_unix(&date, team.config.report_due_et)
            .map(|due| due + team.config.missing_row_grace_hours * 3600.0);
        let due_passed = due.is_some_and(|due| now > due);
        let mut missing: Vec<Value> = Vec::new();
        if team.enabled() && due_passed {
            let (nodes, _, registry) = self.control_view()?;
            let have: BTreeSet<String> = crate::team_mode::read_rows(&self.registry, &date)
                .0
                .iter()
                .filter_map(|row| row.get("report").and_then(Value::as_str))
                .map(str::to_owned)
                .collect();
            for node in &nodes {
                if !node.reachable {
                    continue;
                }
                let Some(parent) =
                    tree_parent(&nodes, &registry, node).map(|parent| parent.name.clone())
                else {
                    continue;
                };
                if manager.as_deref().is_some_and(|named| named != parent) {
                    continue;
                }
                if !have.contains(&node.name) {
                    missing.push(json!({"report": node.name, "manager": parent}));
                }
            }
        }
        Ok(json!({
            "date": date,
            "team_mode_enabled": team.enabled(),
            "due_passed": due_passed,
            "rows": rows,
            "missing": missing,
            "errors": errors,
        }))
    }

    /// List (or, with `apply`, remove) report days before `before`
    /// (default: every day past the retention window). Dry-run unless
    /// `apply` is set; only this command deletes report days.
    pub fn report_prune(&self, before: Option<String>, apply: bool) -> Result<Value> {
        let team = crate::team_mode::load(&self.registry);
        let today = crate::team_mode::et_date(now_seconds());
        let mut dates: Vec<String> = match before {
            Some(before) => {
                if !crate::team_mode::valid_report_date(&before) {
                    return Err(fail(format!(
                        "{before:?} is not a report day (YYYY-MM-DD, Eastern)"
                    )));
                }
                if before.as_str() > today.as_str() {
                    return Err(fail(format!(
                        "--before {before} is after today ({today} ET); refusing to prune \
                         current or future report days"
                    )));
                }
                crate::team_mode::row_dates(&self.registry)
                    .into_iter()
                    .filter(|date| date.as_str() < before.as_str())
                    .collect()
            }
            None => {
                crate::team_mode::prunable_dates(&self.registry, &today, team.config.retention_days)
            }
        };
        dates.sort();
        let mut removed: Vec<String> = Vec::new();
        if apply {
            for date in &dates {
                crate::team_mode::remove_date(&self.registry, date).map_err(fail)?;
                removed.push(date.clone());
            }
        }
        Ok(json!({
            "prunable": dates,
            "removed": removed,
            "applied": apply,
            "retention_days": team.config.retention_days,
        }))
    }

    /// Record `agent_name`'s team-mode roles (#2923), or clear them with an
    /// empty list. Display-only: no command enforces a role, and setting one
    /// never prompts the agent.
    pub fn set_team_roles(&self, agent_name: &str, roles: Vec<String>) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        let previous = record.team_roles();
        if previous != roles {
            record.set_team_roles(&roles);
            self.save(&record)?;
        }
        Ok(json!({
            "name": record.name,
            "team_roles": roles,
            "previous": previous,
        }))
    }

    /// Mark `agent_name` standing or not (#901 watch-standing-agents): `watch-agents` then
    /// reports no idle-without-verdict episode for it, and every other notice stays. The flag is
    /// part of the record, so it follows the agent through rename, restore and revive.
    pub fn set_standing(&self, agent_name: &str, standing: bool) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let mut record = self.load(agent_name)?;
        let previous = record.standing();
        record.set_standing(standing);
        if previous != standing {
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
    /// finding the coordinator. A clear is never refused: it removes the stamp.
    pub fn set_launch_args_allowing(
        &self,
        agent_name: &str,
        change: &LaunchArgsChange,
        allow_coordinator: bool,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        // An interrupted revive finishes from its journal, which would
        // overwrite this change: refuse by name, as refresh-profile does.
        if super::revive::journals(&self.registry)?
            .iter()
            .any(|journal| journal.name == agent_name)
        {
            return Err(fail(format!(
                "agent '{agent_name}' has an interrupted revive; run `agentctl revive {agent_name}` to finish it before changing its launch arguments"
            )));
        }
        let mut record = self.load(agent_name)?;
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
                    let root = crate::profiles::configuration_root(
                        Path::new(&record.cwd),
                        &self.registry,
                        false,
                    )?;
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
                let root = crate::profiles::configuration_root(
                    Path::new(&record.cwd),
                    &self.registry,
                    false,
                )?;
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
                let root = crate::profiles::configuration_root(
                    Path::new(&record.cwd),
                    &self.registry,
                    false,
                )?;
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
    /// `managed_by` that is registered here, and the rest under the root.
    pub fn tree(&self) -> Result<Value> {
        let records = self.readable_records()?;
        let designation = self.designated_record(&records)?;
        let designated = designation
            .as_ref()
            .and_then(|(_, record)| record.as_ref().map(|record| record.name.clone()));
        let nodes = Self::control_nodes(&records);
        let registry = self.registry_text();
        let boot = agent_queue::identity::current_boot_id().ok();
        // Each agent's parent, or `None` for a root. An edge into a cycle is cut at the agent
        // where the cycle was found.
        let mut parents: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut notes: BTreeMap<String, &'static str> = BTreeMap::new();
        for node in &nodes {
            let parent =
                tree_parent(&nodes, Path::new(&registry), node).map(|parent| parent.name.clone());
            let note = match (&node.managed_by, &parent) {
                (None, _) => "unmanaged",
                (Some(_), None) => "manager-not-here",
                (Some(_), Some(_)) => "managed",
            };
            notes.insert(node.name.clone(), note);
            parents.insert(node.name.clone(), parent);
        }
        for node in &nodes {
            let mut seen = BTreeSet::from([node.name.clone()]);
            let mut current = parents.get(&node.name).cloned().flatten();
            while let Some(name) = current {
                if !seen.insert(name.clone()) {
                    // Cut the cycle at the agent the walk started from only when that agent is
                    // on it; one that merely leads into a cycle keeps its parent.
                    if name == node.name {
                        parents.insert(node.name.clone(), None);
                        notes.insert(node.name.clone(), "cycle");
                    }
                    break;
                }
                current = parents.get(&name).cloned().flatten();
            }
        }
        // Agents with no parent other than the coordinator itself hang under the coordinator.
        if let Some(root) = designated.as_deref() {
            parents.insert(root.to_owned(), None);
            for (name, parent) in parents.iter_mut() {
                if parent.is_none() && name != root {
                    *parent = Some(root.to_owned());
                }
            }
        }
        let restore_agents = restore_agent_names(&self.registry);
        // Team mode (#2923): the live-direct-report count the cap is judged
        // on, per manager. Live-only, unlike `children_count`.
        let team = crate::team_mode::load(&self.registry);
        let live_children: BTreeMap<String, usize> = nodes
            .iter()
            .map(|node| {
                (
                    node.name.clone(),
                    direct_children(&nodes, Path::new(&registry), &node.name, true).len(),
                )
            })
            .collect();
        fn build(
            name: &str,
            records: &[AgentRecord],
            parents: &BTreeMap<String, Option<String>>,
            notes: &BTreeMap<String, &'static str>,
            designated: Option<&str>,
            boot: Option<&str>,
            restore_agents: &BTreeSet<String>,
            live_children: &BTreeMap<String, usize>,
            team_cap: Option<usize>,
        ) -> Value {
            let record = records.iter().find(|record| record.name == name);
            let children: Vec<Value> = parents
                .iter()
                .filter(|(_, parent)| parent.as_deref() == Some(name))
                .map(|(child, _)| {
                    build(
                        child,
                        records,
                        parents,
                        notes,
                        designated,
                        boot,
                        restore_agents,
                        live_children,
                        team_cap,
                    )
                })
                .collect();
            let (pinned, pinned_source) = record.map_or((false, "none"), |record| {
                pinned_classification(record, designated, restore_agents, !children.is_empty())
            });
            let live = live_children.get(name).copied().unwrap_or(0);
            let mut node = json!({
                "name": name,
                "token": record.map(|record| record.token.clone()),
                "lifecycle": record.map(|record| record.lifecycle.clone()),
                "harness": record.map(|record| record.harness.clone()),
                "coordinator": Some(name) == designated,
                "control": if Some(name) == designated { "designated-coordinator" } else { notes.get(name).copied().unwrap_or("unmanaged") },
                "created_by": record.and_then(|record| record.edge(CREATED_BY)),
                "managed_by": record.and_then(|record| record.edge(MANAGED_BY)),
                // Whom this agent reports to in the tree: its resolved
                // parent, with the coordinator fallback applied; null for
                // a root. `control` says whether that parent is a recorded
                // manager or the fallback.
                "reports_to": parents.get(name).cloned().flatten(),
                "team_roles": record.map(|record| record.team_roles()).unwrap_or_default(),
                "live_children": live,
                "harness_pid": record.and_then(|record| record.current_harness_pid(boot)),
                "pinned": pinned,
                "pinned_source": pinned_source,
                "children": children,
            });
            if let Some(cap) = team_cap {
                node["over_cap"] = json!(live > cap);
            }
            node
        }
        let team_cap = team.enabled().then_some(team.config.direct_report_cap);
        let roots: Vec<Value> = parents
            .iter()
            .filter(|(_, parent)| parent.is_none())
            .map(|(name, _)| {
                build(
                    name,
                    &records,
                    &parents,
                    &notes,
                    designated.as_deref(),
                    boot.as_deref(),
                    &restore_agents,
                    &live_children,
                    team_cap,
                )
            })
            .collect();
        Ok(json!({
            "registry": self.registry_text(),
            "coordinator": designated,
            "designation": designation.map(|(designation, current)| json!({
                "name": designation.name,
                "token": designation.token,
                "resolved": current.is_some(),
            })),
            "agents": records.len(),
            "team_mode": {
                "enabled": team.enabled(),
                "direct_report_cap": team.config.direct_report_cap,
                "config_error": team.error,
            },
            "roots": roots,
        }))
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
        if let Some(roles) = node["team_roles"].as_array() {
            for role in roles.iter().filter_map(Value::as_str) {
                facts.push(format!("[{role}]"));
            }
        }
        if node["over_cap"] == true {
            facts.push(format!(
                "over cap: {} live direct reports",
                node["live_children"].as_u64().unwrap_or(0)
            ));
        }
        match node["control"].as_str() {
            Some("unmanaged") if !top => facts.push("no manager recorded".to_owned()),
            Some("manager-not-here") => facts.push(format!(
                "managed by {} outside this registry or stopped",
                node["managed_by"]["agent"].as_str().unwrap_or("?")
            )),
            Some("cycle") => facts.push("managed_by forms a cycle; cut here".to_owned()),
            _ => {}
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
    }
    for root in tree["roots"].as_array().into_iter().flatten() {
        line(root, "", true, true, &mut out);
    }
    if tree["roots"].as_array().is_none_or(Vec::is_empty) {
        out.push_str("(no agents registered)\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
            managed_by,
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
    fn tree_render_marks_team_roles_and_over_cap() {
        let tree = json!({
            "coordinator": "coord",
            "roots": [{
                "name": "coord",
                "lifecycle": "running",
                "coordinator": true,
                "pinned": false,
                "control": "designated-coordinator",
                "team_roles": ["liaison", "coordinator"],
                "live_children": 6,
                "over_cap": true,
                "children": [{
                    "name": "lane-a",
                    "lifecycle": "running",
                    "coordinator": false,
                    "pinned": false,
                    "control": "managed",
                    "team_roles": ["worker"],
                    "live_children": 0,
                    "children": [],
                }],
            }],
        });
        let rendered = render_tree(&tree);
        assert!(rendered.contains("[liaison]"), "{rendered}");
        assert!(rendered.contains("[coordinator]"), "{rendered}");
        assert!(
            rendered.contains("over cap: 6 live direct reports"),
            "{rendered}"
        );
        assert!(rendered.contains("[worker]"), "{rendered}");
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
