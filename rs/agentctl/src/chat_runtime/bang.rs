//! Owner-only `!` commands the chat bridge answers itself (#917 chat-bang-commands).
//!
//! A message whose text starts with `!` from a permanent owner is never typed into an
//! agent's pane. The bridge answers `!help` and `!who` itself, and `!@NAME` opens a
//! Slack thread bound to that agent: later owner messages in the thread are admitted
//! as requests for that agent, not for the bridge's own target. The registry is read
//! as plain `agent.json` documents, the same evidence `agentctl tree` renders, so the
//! bridge needs no Herdr client to answer.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The help text every `!help` (and every unrecognised `!` command) posts.
pub(crate) const HELP_TEXT: &str = "**Owner commands** (handled by the bridge, never sent to an agent):\n\
- `!help` — this list\n\
- `!who` — the sub-agents of this coordinator: the managed-by tree, Pinned (persistent lanes) first, then Ephemeral\n\
- `!who NAME` — one agent in detail\n\
- `!@NAME <message>` — open a new thread bound to NAME and send it <message>; later messages in that thread go to NAME\n\
- `!end` — in a bound thread, end the binding; later messages there go to the coordinator\n\
\n\
Talk to the coordinator by writing normally.\n\
No command handy? Just ask your coordinator in plain words (e.g. \"open a thread with liteinst\") and it will open the thread for you.";

/// The outbound operation ID for one bridge-posted `!` answer: deterministic from the
/// command message, so a provider replay reuses it and the helper dedupes the post.
pub(crate) fn bang_operation_id(channel_id: &str, message_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"chat-bang\0");
    hasher.update(channel_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(message_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8],
        bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// One parsed `!` command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Bang {
    /// `!help`, a bare `!`, or an unrecognised `!` command: post [`HELP_TEXT`].
    Help,
    /// `!who` or `!who NAME`.
    Who(Option<String>),
    /// `!@NAME` or `!@NAME <message>`: open a thread bound to that agent.
    At(String, Option<String>),
    /// `!end`: end this thread's binding.
    End,
}

/// One Slack thread bound to an agent (#917). Stored in `thread-bindings.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ThreadBinding {
    /// Provider channel the thread lives in.
    pub channel_id: String,
    /// Provider thread ID (the `!@` message's own thread).
    pub thread_id: String,
    /// Bound agent's registered name when bound.
    pub agent_name: String,
    /// Bound agent's generation token when bound.
    pub agent_token: String,
    /// The `!@` message that opened the thread.
    pub root_message_id: String,
    /// When the binding opened, Unix milliseconds.
    pub opened_at_millis: u64,
    /// `active` or `ended`.
    pub state: String,
    /// Why it ended, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_reason: Option<String>,
    /// Deterministic agentctl queue ID of the parent notice.
    pub parent_notice_id: String,
    /// Whether the parent notice has been queued.
    pub parent_notified: bool,
}

impl ThreadBinding {
    /// Whether owner messages in this thread route to the bound agent.
    pub fn is_active(&self) -> bool {
        self.state == "active"
    }
}

/// How one active binding resolves against the registry (#2744).
///
/// The bound generation token decides, not the name alone: a record whose
/// *current* token is the bound token is the same generation under a new
/// name (a rename), while a record that only lists the bound token among
/// its *former* tokens is a successor generation that replaced the bound
/// agent. Only a same-generation record can be followed; a successor ends
/// the binding, as the userguide promises for a replaced agent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BindingResolution {
    /// Same name, running: deliver as bound. Carries the record's current
    /// token, which replaces the stored one after a revive rotates it.
    Alive { agent_token: String },
    /// Same generation under a different name, running: follow it.
    Follow {
        agent_name: String,
        agent_token: String,
    },
    /// Stopped, replaced, vanished, or taken over by an unrelated record
    /// reusing the name: the binding ends.
    Dead,
}

/// Resolve `binding` against registry `agents` (see [`BindingResolution`]).
///
/// The four lineage cases, and why each resolves as it does:
///
/// - a plain rename keeps the generation's current token, so the record
///   whose *current* token matches follows under its new name (`Follow`);
/// - a plain same-name revive rotates the token but lists the bound token
///   among its former tokens when that token is referenced by an edge or
///   the coordinator designation, so the same name stays `Alive` and the
///   stored token is refreshed;
/// - a revive under a new name (revive plus rename) is `Dead`: the revived
///   record's current token is new and the bound token is at most a former
///   token, which is exactly the successor shape, so the binding ends and
///   the owner can bind the new agent deliberately;
/// - a same-name revive whose token is referenced by no edge or
///   designation carries no former-token lineage at all, so it too is
///   `Dead`. Ending is the safe side in every ambiguous case: the thread
///   gets a notice and later messages go to the coordinator, never to an
///   agent whose identity was not proved.
///
/// A binding with an empty stored token proves nothing about any record,
/// so it is `Dead` rather than alive for whichever same-name agent runs.
pub(crate) fn resolve_binding(binding: &ThreadBinding, agents: &[BangAgent]) -> BindingResolution {
    if binding.agent_token.is_empty() {
        return BindingResolution::Dead;
    }
    let running = |agent: &BangAgent| matches!(agent.lifecycle.as_str(), "running" | "starting");
    if let Some(agent) = agents
        .iter()
        .find(|agent| !agent.token.is_empty() && agent.token == binding.agent_token)
    {
        if !running(agent) {
            return BindingResolution::Dead;
        }
        return if agent.name == binding.agent_name {
            BindingResolution::Alive {
                agent_token: agent.token.clone(),
            }
        } else {
            BindingResolution::Follow {
                agent_name: agent.name.clone(),
                agent_token: agent.token.clone(),
            }
        };
    }
    let Some(agent) = agents.iter().find(|agent| agent.name == binding.agent_name) else {
        return BindingResolution::Dead;
    };
    let same_lineage =
        agent.token == binding.agent_token || agent.former_tokens.contains(&binding.agent_token);
    if running(agent) && same_lineage {
        BindingResolution::Alive {
            agent_token: agent.token.clone(),
        }
    } else {
        BindingResolution::Dead
    }
}

/// Why a binding is ending, for its thread notice (#2744).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeadReason {
    /// A record with the bound name exists and is not running.
    Stopped,
    /// A successor or an unrelated record holds the name or the lineage.
    Replaced,
    /// No record carries the bound name or token.
    Vanished,
}

impl DeadReason {
    /// The notice's middle sentence for this reason.
    pub(crate) fn sentence(self) -> &'static str {
        match self {
            DeadReason::Stopped => "the agent stopped",
            DeadReason::Replaced => "the agent was replaced",
            DeadReason::Vanished => "the agent is gone",
        }
    }
}

/// Classify why `binding` is dead against `agents`, for its notice.
pub(crate) fn dead_reason(binding: &ThreadBinding, agents: &[BangAgent]) -> DeadReason {
    let by_name = agents.iter().find(|agent| agent.name == binding.agent_name);
    if let Some(agent) = by_name {
        if matches!(agent.lifecycle.as_str(), "running" | "starting") {
            return DeadReason::Replaced;
        }
        return DeadReason::Stopped;
    }
    let lineage = agents.iter().any(|agent| {
        agent.token == binding.agent_token || agent.former_tokens.contains(&binding.agent_token)
    });
    if lineage {
        DeadReason::Replaced
    } else {
        DeadReason::Vanished
    }
}

/// The parent notice for one new bound thread (#917): sent once, by queue ID.
pub(crate) fn parent_notice_body(binding: &ThreadBinding, bridge_state_dir: &Path) -> String {
    format!(
        "[chat-bridge] The owner is talking directly to {} in a bound Slack thread.\n\
         You are not in that loop. Catch up any time:\n  agentctl read {}\n  \
         agentctl chat thread --bridge-state {} --thread {}\n\
         This notice is sent once per bound thread.",
        binding.agent_name,
        binding.agent_name,
        bridge_state_dir.display(),
        binding.thread_id,
    )
}

/// The deterministic queue ID of `binding`'s parent notice.
pub(crate) fn parent_notice_id(thread_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(thread_id.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("chat-bind-{hex}")
}

/// Parse `text` as a `!` command, or `None` when it is an ordinary message. Only a `!` as
/// the very first character counts, so quoted or forwarded text never triggers.
pub(crate) fn parse_bang(text: &str) -> Option<Bang> {
    let trimmed = text.trim_end();
    if !trimmed.starts_with('!') {
        return None;
    }
    let mut words = trimmed.split_whitespace();
    let first = words.next();
    if let Some(at) = first.and_then(|word| word.strip_prefix("!@")) {
        if agent_queue::registry::is_agent_name(at) {
            let message = trimmed[first.map_or(0, str::len)..].trim_start().to_owned();
            return Some(Bang::At(
                at.to_owned(),
                (!message.is_empty()).then_some(message),
            ));
        }
        return Some(Bang::Help);
    }
    match first {
        Some("!end") => {
            if words.next().is_some() {
                return Some(Bang::Help);
            }
            Some(Bang::End)
        }
        Some("!who") => {
            let name = words.next().map(str::to_owned);
            if words.next().is_some() {
                return Some(Bang::Help);
            }
            match name {
                Some(name) if agent_queue::registry::is_agent_name(&name) => {
                    Some(Bang::Who(Some(name)))
                }
                Some(_) => Some(Bang::Help),
                None => Some(Bang::Who(None)),
            }
        }
        _ => Some(Bang::Help),
    }
}

/// One agent as `!who` renders it, read from its `agent.json`.
#[derive(Clone, Debug)]
pub(crate) struct BangAgent {
    pub name: String,
    pub token: String,
    pub lifecycle: String,
    pub harness: String,
    pub model: String,
    pub profile: Option<String>,
    pub cwd: Option<String>,
    pub pane_id: Option<String>,
    pub created_at: Option<f64>,
    pub managed_by: Option<(String, String)>,
    pub created_by: Option<String>,
    pub former_tokens: Vec<String>,
    pub pinned: bool,
    pub pinned_source: String,
    pub pinned_explicit: Option<bool>,
    pub parent: Option<String>,
    /// What the agent is for (#1342 agent-purpose-line), detail view only.
    pub purpose: Option<String>,
}

/// The registry as one `!who` answer sees it.
#[derive(Clone, Debug)]
pub(crate) struct BangSnapshot {
    pub coordinator: Option<String>,
    pub host: String,
    pub agents: Vec<BangAgent>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn edge_agent_token(value: &Value, key: &str) -> Option<(String, String)> {
    let edge = value.get(key)?;
    Some((text(edge, "agent")?, text(edge, "token")?))
}

/// Read the registry at `registry` for a `!who` answer. Unreadable records are skipped,
/// as `agentctl tree` skips them.
pub(crate) fn snapshot(registry: &Path) -> BangSnapshot {
    snapshot_strict(registry, false).unwrap_or_else(|_| BangSnapshot {
        coordinator: None,
        host: "this host".to_owned(),
        agents: Vec::new(),
    })
}

/// [`snapshot`], but refusing a partial read (#2744): an error names the
/// listing or record that could not be read, so a caller deciding whether
/// a bound agent is *gone* never acts on a registry it only half read. A
/// name absent from a complete listing is confirmed absent: its registry
/// directory is not there.
pub(crate) fn snapshot_checked(registry: &Path) -> Result<BangSnapshot, String> {
    snapshot_strict(registry, true)
}

fn snapshot_strict(registry: &Path, strict: bool) -> Result<BangSnapshot, String> {
    let host = crate::subagents::local_hostname()
        .map(|name| name.split('.').next().unwrap_or(&name).to_owned())
        .unwrap_or_else(|| "this host".to_owned());
    let coordinator = std::fs::read_to_string(registry.join("coordinator.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|document| text(&document, "name"));
    let profiles: BTreeMap<String, Option<String>> =
        std::fs::read_to_string(registry.join("profiles.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|document| {
                document.get("profiles")?.as_object().map(|profiles| {
                    profiles
                        .iter()
                        .map(|(name, profile)| (name.clone(), text(profile, "model")))
                        .collect()
                })
            })
            .unwrap_or_default();
    let restore_agents = crate::subagents::restore_agent_names(registry);
    let names = match agent_queue::registry::names(registry) {
        Ok(names) => names,
        Err(error) if strict => {
            return Err(format!(
                "the registry at {} could not be listed: {error}",
                registry.display()
            ));
        }
        Err(_) => Vec::new(),
    };
    let mut agents: Vec<BangAgent> = Vec::new();
    for name in &names {
        let directory = match agent_queue::registry::directory(registry, name) {
            Ok(directory) => directory,
            Err(error) if strict => {
                return Err(format!("agent {name}'s registry directory: {error}"));
            }
            Err(_) => continue,
        };
        let bytes = match std::fs::read(directory.join("agent.json")) {
            Ok(bytes) => bytes,
            Err(error) if strict => {
                return Err(format!("agent {name}'s record could not be read: {error}"));
            }
            Err(_) => continue,
        };
        let record = match serde_json::from_slice::<Value>(&bytes) {
            Ok(record) => record,
            Err(error) if strict => {
                return Err(format!(
                    "agent {name}'s record could not be parsed: {error}"
                ));
            }
            Err(_) => continue,
        };
        let profile = text(&record, "profile");
        let resolved_model = text(&record, "resolved_model");
        // Declared first, then what the harness itself recorded (shown as the
        // default it is, #1340), then the profile, then unknown.
        let model = text(&record, "model")
            .or_else(|| {
                resolved_model
                    .as_ref()
                    .map(|model| format!("default ({model})"))
            })
            .or_else(|| {
                profile
                    .as_ref()
                    .and_then(|name| profiles.get(name).cloned().flatten())
            })
            .unwrap_or_else(|| "unknown".to_owned());
        agents.push(BangAgent {
            name: name.clone(),
            token: text(&record, "token").unwrap_or_default(),
            lifecycle: text(&record, "lifecycle").unwrap_or_else(|| "unknown".to_owned()),
            harness: text(&record, "harness").unwrap_or_else(|| "unknown".to_owned()),
            model,
            profile,
            cwd: text(&record, "cwd"),
            pane_id: text(&record, "pane_id"),
            created_at: record.get("created_at").and_then(Value::as_f64),
            managed_by: edge_agent_token(&record, "managed_by"),
            created_by: edge_agent_token(&record, "created_by").map(|(agent, _)| agent),
            former_tokens: record
                .get("former_tokens")
                .and_then(Value::as_array)
                .map(|tokens| {
                    tokens
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            pinned: false,
            pinned_source: "none".to_owned(),
            pinned_explicit: record.get("pinned").and_then(Value::as_bool),
            parent: None,
            purpose: text(&record, "purpose").or_else(|| {
                record
                    .get("extensions")
                    .and_then(|extensions| text(extensions, "purpose"))
            }),
        });
    }
    // Parents resolve by token, so a rename or revive keeps the edge (as in control::tree).
    let by_token: BTreeMap<String, String> = agents
        .iter()
        .flat_map(|agent| {
            std::iter::once((agent.token.clone(), agent.name.clone())).chain(
                agent
                    .former_tokens
                    .iter()
                    .map(|token| (token.clone(), agent.name.clone())),
            )
        })
        .filter(|(token, _)| !token.is_empty())
        .collect();
    for agent in &mut agents {
        let parent = agent
            .managed_by
            .as_ref()
            .and_then(|(_, token)| by_token.get(token).cloned())
            .filter(|parent| parent != &agent.name);
        agent.parent = parent;
    }
    if let Some(root) = coordinator.clone() {
        for agent in &mut agents {
            if agent.parent.is_none() && agent.name != root {
                agent.parent = Some(root.clone());
            }
        }
    }
    let has_children: BTreeSet<String> = agents
        .iter()
        .filter_map(|agent| agent.parent.clone())
        .collect();
    for agent in &mut agents {
        let (pinned, source) = if let Some(value) = agent.pinned_explicit {
            (value, "explicit")
        } else if coordinator.as_deref() == Some(agent.name.as_str()) {
            (true, "coordinator")
        } else if restore_agents.contains(&agent.name) {
            (true, "restore")
        } else if has_children.contains(&agent.name) {
            (true, "manager")
        } else {
            (false, "none")
        };
        agent.pinned = pinned;
        agent.pinned_source = source.to_owned();
    }
    Ok(BangSnapshot {
        coordinator,
        host,
        agents,
    })
}

const MAX_WHO_AGENTS: usize = 50;

/// Render `!who`: the managed-by tree under the designated coordinator, Pinned first.
pub(crate) fn render_who(snapshot: &BangSnapshot) -> String {
    let mut out = String::new();
    let root_name = snapshot
        .coordinator
        .clone()
        .unwrap_or_else(|| "(no coordinator designated)".to_owned());
    out.push_str(&format!(
        "Sub-agents of {root_name} (host {}) — {} agent(s)\n",
        snapshot.host,
        snapshot.agents.len()
    ));
    if snapshot.agents.is_empty() {
        out.push_str("(no agents registered)\n");
        return out;
    }
    let children: BTreeMap<String, Vec<String>> = {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for agent in &snapshot.agents {
            if let Some(parent) = &agent.parent {
                map.entry(parent.clone())
                    .or_default()
                    .push(agent.name.clone());
            }
        }
        for list in map.values_mut() {
            list.sort();
        }
        map
    };
    let by_name: BTreeMap<&str, &BangAgent> = snapshot
        .agents
        .iter()
        .map(|agent| (agent.name.as_str(), agent))
        .collect();
    let mut shown = 0_usize;
    #[allow(clippy::too_many_arguments)]
    fn walk(
        name: &str,
        depth: usize,
        by_name: &BTreeMap<&str, &BangAgent>,
        children: &BTreeMap<String, Vec<String>>,
        seen: &mut BTreeSet<String>,
        lines: &mut Vec<String>,
        shown: &mut usize,
    ) {
        if *shown >= MAX_WHO_AGENTS || !seen.insert(name.to_owned()) {
            return;
        }
        *shown += 1;
        if let Some(agent) = by_name.get(name) {
            // Nested bullets carry the managed-by tree (#1339): no suffix.
            lines.push(format!(
                "{}- {} — {}/{} — {}",
                "  ".repeat(depth),
                agent.name,
                agent.harness,
                agent.model,
                agent.lifecycle
            ));
        }
        if let Some(kids) = children.get(name) {
            for kid in kids {
                walk(kid, depth + 1, by_name, children, seen, lines, shown);
            }
        }
    }
    // Section order follows the tree: pinned subtrees first, then ephemeral ones.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut ordered_roots: Vec<&BangAgent> = snapshot
        .agents
        .iter()
        .filter(|agent| {
            agent.parent.is_none() || snapshot.coordinator.as_deref() == Some(agent.name.as_str())
        })
        .collect();
    ordered_roots.sort_by_key(|agent| agent.name.clone());
    if let Some(root) = &snapshot.coordinator {
        ordered_roots.sort_by_key(|agent| agent.name != *root);
    }
    let mut pinned_lines: Vec<String> = Vec::new();
    let mut ephemeral_lines: Vec<String> = Vec::new();
    for root in &ordered_roots {
        let mut local: Vec<String> = Vec::new();
        let mut local_shown = 0_usize;
        walk(
            &root.name,
            0,
            &by_name,
            &children,
            &mut seen,
            &mut local,
            &mut local_shown,
        );
        if root.pinned {
            pinned_lines.extend(local);
        } else {
            ephemeral_lines.extend(local);
        }
    }
    // Agents whose parent chain never reached a root (a cycle cut) still appear.
    let mut rest: Vec<&BangAgent> = snapshot
        .agents
        .iter()
        .filter(|agent| !seen.contains(&agent.name))
        .collect();
    rest.sort_by_key(|agent| agent.name.clone());
    for agent in rest {
        if shown >= MAX_WHO_AGENTS {
            break;
        }
        shown += 1;
        let line = format!(
            "- {} — {}/{} — {} — managed by {}",
            agent.name,
            agent.harness,
            agent.model,
            agent.lifecycle,
            agent.parent.as_deref().unwrap_or("?")
        );
        if agent.pinned {
            pinned_lines.push(line);
        } else {
            ephemeral_lines.push(line);
        }
    }
    out.push_str("\n**Pinned (persistent lanes):**\n");
    if pinned_lines.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for line in &pinned_lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("\n**Ephemeral:**\n");
    if ephemeral_lines.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for line in &ephemeral_lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    if snapshot.agents.len() > MAX_WHO_AGENTS {
        out.push_str(&format!(
            "\n… and {} more — !who NAME for one agent\n",
            snapshot.agents.len() - MAX_WHO_AGENTS
        ));
    }
    out.push_str("\nDetails: !who NAME · Help: !help");
    out
}

/// Render `!who NAME`, or the unknown-name answer with near matches.
pub(crate) fn render_who_one(snapshot: &BangSnapshot, name: &str) -> String {
    let Some(agent) = snapshot.agents.iter().find(|agent| agent.name == name) else {
        let names: Vec<&str> = snapshot
            .agents
            .iter()
            .map(|agent| agent.name.as_str())
            .collect();
        let near = near_matches(&names, name);
        let mut out = format!("No agent named {name:?} is registered here.\n");
        if !near.is_empty() {
            out.push_str(&format!("Near matches: {}\n", near.join(", ")));
        }
        out.push_str(&render_who(snapshot));
        return out;
    };
    let mut out = format!(
        "**{}** — {}/{} — {}\n",
        agent.name, agent.harness, agent.model, agent.lifecycle
    );
    out.push_str(&format!(
        "- pinned: {} ({})\n",
        if agent.pinned { "yes" } else { "no" },
        agent.pinned_source
    ));
    if let Some((manager, _)) = &agent.managed_by {
        out.push_str(&format!("- managed by: {manager}\n"));
    } else if let Some(parent) = &agent.parent {
        out.push_str(&format!(
            "- managed by: {parent} (designated coordinator)\n"
        ));
    } else {
        out.push_str("- managed by: (none recorded)\n");
    }
    if let Some(purpose) = &agent.purpose {
        out.push_str(&format!("- purpose: {purpose}\n"));
    }
    if let Some(creator) = &agent.created_by {
        out.push_str(&format!("- created by: {creator}\n"));
    }
    if let Some(profile) = &agent.profile {
        out.push_str(&format!("- profile: {profile}\n"));
    }
    if let Some(cwd) = &agent.cwd {
        out.push_str(&format!("- cwd: {cwd}\n"));
    }
    if let Some(pane) = &agent.pane_id {
        out.push_str(&format!("- pane: {pane}\n"));
    }
    if let Some(created) = agent.created_at {
        out.push_str(&format!("- created_at: {created}\n"));
    }
    out.push_str(&format!("- host: {}\n", snapshot.host));
    out.push_str(&format!(
        "Inspect: agentctl read {} · agentctl status {}",
        agent.name, agent.name
    ));
    out
}

/// Names close to `query`: prefix matches, then substring, then edit distance at most 2.
pub(crate) fn near_matches(names: &[&str], query: &str) -> Vec<String> {
    let mut scored: Vec<(u8, String)> = Vec::new();
    for name in names {
        let rank = if name.starts_with(query) {
            0
        } else if name.contains(query) {
            1
        } else if levenshtein(name, query) <= 2 {
            2
        } else {
            continue;
        };
        scored.push((rank, (*name).to_owned()));
    }
    scored.sort();
    scored.into_iter().take(5).map(|(_, name)| name).collect()
}

fn levenshtein(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (i, a) in left.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, b) in right.iter().enumerate() {
            current.push(std::cmp::min(
                std::cmp::min(current[j] + 1, previous[j + 1] + 1),
                previous[j] + usize::from(a != b),
            ));
        }
        previous = current;
    }
    previous[right.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_leading_bang_parses() {
        assert_eq!(parse_bang("!help"), Some(Bang::Help));
        assert_eq!(parse_bang("!who"), Some(Bang::Who(None)));
        assert_eq!(
            parse_bang("!who mu-bang"),
            Some(Bang::Who(Some("mu-bang".to_owned())))
        );
        assert_eq!(parse_bang("!who Bad Name"), Some(Bang::Help));
        assert_eq!(parse_bang("hello !who"), None);
        assert_eq!(parse_bang(" !who"), None);
        assert_eq!(
            parse_bang("!@worker hello\nthere"),
            Some(Bang::At(
                "worker".to_owned(),
                Some("hello\nthere".to_owned())
            ))
        );
        assert_eq!(
            parse_bang("!@worker"),
            Some(Bang::At("worker".to_owned(), None))
        );
        assert_eq!(parse_bang("!@Bad Name hi"), Some(Bang::Help));
        assert_eq!(parse_bang("!end"), Some(Bang::End));
        assert_eq!(parse_bang("!end now"), Some(Bang::Help));
    }

    #[test]
    fn who_answers_render_as_markdown() {
        let agent = |name: &str, parent: Option<&str>, pinned: bool| BangAgent {
            name: name.to_owned(),
            token: format!("t-{name}"),
            lifecycle: "running".to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            profile: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: parent.map(|p| (p.to_owned(), format!("t-{p}"))),
            created_by: None,
            former_tokens: Vec::new(),
            pinned,
            pinned_source: "test".to_owned(),
            pinned_explicit: None,
            parent: parent.map(str::to_owned),
            purpose: (name == "worker").then(|| "fix the parser".to_owned()),
        };
        let snapshot = BangSnapshot {
            coordinator: Some("coordb".to_owned()),
            host: "devbig014".to_owned(),
            agents: vec![
                agent("coordb", None, true),
                agent("lieutenant", Some("coordb"), true),
                agent("worker", Some("lieutenant"), false),
            ],
        };
        let who = render_who(&snapshot);
        assert!(who.contains("**Pinned (persistent lanes):**"), "{who}");
        assert!(who.contains("**Ephemeral:**"), "{who}");
        assert!(who.contains("- coordb — claude/opus — running"), "{who}");
        assert!(
            who.contains("  - lieutenant — claude/opus — running"),
            "{who}"
        );
        assert!(
            who.contains("    - worker — claude/opus — running"),
            "{who}"
        );
        assert!(!who.contains("managed by lieutenant"), "{who}");
        let one = render_who_one(&snapshot, "worker");
        assert!(one.contains("**worker** — claude/opus — running"), "{one}");
        assert!(one.contains("- managed by: lieutenant"), "{one}");
        // #1342: purpose is a detail-view line only; the tree stays terse.
        assert!(one.contains("- purpose: fix the parser"), "{one}");
        assert!(!who.contains("fix the parser"), "{who}");
        assert!(HELP_TEXT.contains("**Owner commands**"));
        assert!(HELP_TEXT.contains("- `!who`"));
    }

    #[test]
    fn who_model_prefers_declared_then_default_resolved_then_profile() {
        // #1340: declared model, then `default (<resolved>)` from what the
        // harness recorded, then the profile's model, then unknown.
        let registry = std::env::temp_dir().join(format!("bang-who-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&registry);
        std::fs::create_dir_all(&registry).unwrap();
        std::fs::write(
            registry.join("profiles.json"),
            r#"{"profiles": {"prof": {"model": "profile-model"}}}"#,
        )
        .unwrap();
        for (name, record) in [
            (
                "w-declared",
                r#"{"token":"t1","lifecycle":"running","harness":"claude","model":"declared-1","resolved_model":"resolved-x","profile":"prof"}"#,
            ),
            (
                "w-resolved",
                r#"{"token":"t2","lifecycle":"running","harness":"claude","resolved_model":"resolved-1","profile":"prof"}"#,
            ),
            (
                "w-profile",
                r#"{"token":"t3","lifecycle":"running","harness":"claude","profile":"prof"}"#,
            ),
            (
                "w-bare",
                r#"{"token":"t4","lifecycle":"running","harness":"claude"}"#,
            ),
        ] {
            let directory = registry.join("agents").join(name);
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("agent.json"), record).unwrap();
        }
        let snapshot = snapshot(&registry);
        let model = |name: &str| {
            snapshot
                .agents
                .iter()
                .find(|agent| agent.name == name)
                .unwrap()
                .model
                .clone()
        };
        assert_eq!(model("w-declared"), "declared-1");
        assert_eq!(model("w-resolved"), "default (resolved-1)");
        assert_eq!(model("w-profile"), "profile-model");
        assert_eq!(model("w-bare"), "unknown");
        assert!(render_who(&snapshot).contains("claude/default (resolved-1)"));
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn binding_resolution_follows_only_a_same_generation_rename() {
        // #2744: the bound token, not the name, decides what a binding may
        // follow. Fakes only; no registry or chat service is touched.
        let agent = |name: &str, token: &str, lifecycle: &str, former: &[&str]| BangAgent {
            name: name.to_owned(),
            token: token.to_owned(),
            lifecycle: lifecycle.to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            profile: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: None,
            created_by: None,
            former_tokens: former.iter().map(|token| (*token).to_owned()).collect(),
            pinned: false,
            pinned_source: "test".to_owned(),
            pinned_explicit: None,
            parent: None,
            purpose: None,
        };
        let binding = ThreadBinding {
            channel_id: "spaces/example".to_owned(),
            thread_id: "spaces/example/threads/one".to_owned(),
            agent_name: "bound-agent".to_owned(),
            agent_token: "tok-old".to_owned(),
            root_message_id: "spaces/example/messages/one".to_owned(),
            opened_at_millis: 0,
            state: "active".to_owned(),
            ended_reason: None,
            parent_notice_id: "chat-bind-test".to_owned(),
            parent_notified: true,
        };
        // Same generation under a new name, current token matches: follow.
        assert_eq!(
            resolve_binding(
                &binding,
                &[agent("renamed-agent", "tok-old", "running", &[])]
            ),
            BindingResolution::Follow {
                agent_name: "renamed-agent".to_owned(),
                agent_token: "tok-old".to_owned(),
            }
        );
        // The incident: a successor running with a new token that only
        // lists the bound token as former is a replacement, not a rename.
        assert_eq!(
            resolve_binding(
                &binding,
                &[agent("successor-agent", "tok-new", "running", &["tok-old"])]
            ),
            BindingResolution::Dead
        );
        // Same name revived with a rotated token (bound token former): alive.
        assert_eq!(
            resolve_binding(
                &binding,
                &[agent("bound-agent", "tok-new", "running", &["tok-old"])]
            ),
            BindingResolution::Alive {
                agent_token: "tok-new".to_owned(),
            }
        );
        // Stopped with no successor, vanished, and an unrelated record
        // reusing the name all end the binding.
        assert_eq!(
            resolve_binding(&binding, &[agent("bound-agent", "tok-old", "stopped", &[])]),
            BindingResolution::Dead
        );
        assert_eq!(resolve_binding(&binding, &[]), BindingResolution::Dead);
        assert_eq!(
            resolve_binding(
                &binding,
                &[agent("bound-agent", "tok-other", "running", &[])]
            ),
            BindingResolution::Dead
        );
    }

    #[test]
    fn checked_snapshot_refuses_a_partial_registry_read() {
        // #2744: a caller deciding an agent is gone must never act on a
        // registry it only half read.
        let registry =
            std::env::temp_dir().join(format!("bang-checked-snapshot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&registry);
        let directory = registry.join("agents").join("worker");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("agent.json"),
            r#"{"token":"t-w","lifecycle":"running","harness":"claude"}"#,
        )
        .unwrap();
        let checked = snapshot_checked(&registry).unwrap();
        assert_eq!(checked.agents.len(), 1);
        assert_eq!(checked.agents[0].name, "worker");
        // One unreadable record refuses the whole checked read, while
        // the tolerant snapshot still answers for display.
        std::fs::write(directory.join("agent.json"), "not json").unwrap();
        let error = snapshot_checked(&registry).unwrap_err();
        assert!(error.contains("worker"), "{error}");
        assert_eq!(snapshot(&registry).agents.len(), 0);
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn near_matches_prefers_prefixes() {
        let names = ["coordb", "mu-bang", "mu-sq", "hands"];
        assert_eq!(near_matches(&names, "mu-"), vec!["mu-bang", "mu-sq"]);
        assert_eq!(near_matches(&names, "hand"), vec!["hands"]);
        assert!(near_matches(&names, "zzzz").is_empty());
    }
}
