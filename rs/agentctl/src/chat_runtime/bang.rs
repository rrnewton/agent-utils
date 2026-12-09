//! Owner-only `!` commands the chat bridge answers itself (#917 chat-bang-commands).
//!
//! A message whose text starts with `!` from a permanent owner is never typed into an
//! agent's pane. The bridge answers `!help` and `!who` itself, and `!@NAME` opens a
//! Slack thread bound to that agent: later owner messages in the thread are admitted
//! as requests for that agent, not for the bridge's own target. The registry is read
//! through the control tree's readable records, the same evidence `agentctl tree`
//! renders, so the bridge needs no Herdr client to answer.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The help text every `!help` (and every unrecognised `!` command) posts.
pub(crate) const HELP_TEXT: &str = "**Owner commands** (handled by the bridge, never sent to an agent):\n\
- `!help` — this list\n\
- `!who` — the sub-agents of this coordinator: the managed-by tree, Pinned (persistent lanes) first, then Ephemeral\n\
- `!who NAME` — one agent in detail\n\
- `!@NAME <message>` — open a new thread bound to NAME and send it <message>; later messages in that thread go to NAME (if Slack turns @NAME's first token into a user mention, the bind still resolves)\n\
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

/// A `!@NAME` bind whose first token Slack rewrote as a user mention (#2953
/// chat-bind-slack-mention-collision).
///
/// `!@...` is one command token. When the bridge receives
/// `!<@U...>-example-lane`, the mention token is a proper prefix of a longer
/// `!@` token (a hyphenated suffix follows with no whitespace), so for bind
/// purposes it is a substitution inside that token, not a genuine user
/// mention. The full agent name is reconstructed as mention-username +
/// suffix. A mention token that is not part of a longer `!@` token (plain
/// mention text, or `!<@U...>` with no hyphen suffix) stays a genuine
/// mention and never parses here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MentionBind {
    /// The mentioned workspace user ID, e.g. `U0ORBIT001`.
    pub user_id: String,
    /// The mention label in `<@U...|label>`, when Slack supplied one.
    pub label: Option<String>,
    /// The rest of the first word after the mention's hyphen.
    pub suffix: String,
    /// The message after the first word, trimmed; `None` when empty.
    pub message: Option<String>,
}

impl MentionBind {
    /// The exact reconstructed name for the labelled form (`label-suffix`).
    pub(crate) fn reconstructed_name(&self) -> Option<String> {
        self.label
            .as_ref()
            .map(|label| format!("{label}-{}", self.suffix))
    }
}

/// Parse `text` as a mention-substituted bind, or `None` when it is not one.
///
/// Accepts a leading `!<@ID>-suffix` and `!@<@ID>-suffix`, with the ID as
/// `<@U...>` or labelled `<@U...|label>`. The suffix is the rest of the first
/// word after the hyphen and must be nonempty; for the labelled form the
/// reconstructed `label-suffix` must itself be an agent name. For the bare
/// form the suffix is validated later by candidate matching (an unmatched
/// suffix yields a collision reply, not a silent fall-through), so only an
/// empty or whitespace-containing suffix is rejected here.
pub(crate) fn parse_mention_bind(text: &str) -> Option<MentionBind> {
    let trimmed = text.trim_end();
    if !trimmed.starts_with('!') {
        return None;
    }
    let first = trimmed.split_whitespace().next()?;
    let after_bang = first.strip_prefix('!')?;
    let mention = after_bang.strip_prefix('@').unwrap_or(after_bang);
    let inner = mention.strip_prefix("<@")?;
    let close = inner.find('>')?;
    let (id_and_label, after) = inner.split_at(close);
    let suffix = after.strip_prefix(">-")?;
    if suffix.is_empty() || suffix.chars().any(char::is_whitespace) {
        return None;
    }
    let (user_id, label) = match id_and_label.split_once('|') {
        Some((user_id, label)) => (user_id, Some(label)),
        None => (id_and_label, None),
    };
    if user_id.is_empty() || !user_id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    let label = match label {
        Some(label) => {
            if label.is_empty()
                || !agent_queue::registry::is_agent_name(&format!("{label}-{suffix}"))
            {
                return None;
            }
            Some(label.to_owned())
        }
        None => None,
    };
    let message = trimmed[first.len()..].trim_start().to_owned();
    Some(MentionBind {
        user_id: user_id.to_owned(),
        label,
        suffix: suffix.to_owned(),
        message: (!message.is_empty()).then_some(message),
    })
}

/// The first hyphen-separated token of an agent name (its whole name when it
/// has no hyphen). This token is the mention-username a reconstruction
/// hypothesises for a `token-suffix` candidate.
pub(crate) fn first_hyphen_token(name: &str) -> &str {
    name.split('-').next().unwrap_or(name)
}

/// Registered names of the form `token-suffix` with a nonempty token, for
/// reconstructing mention-username + suffix: sorted and deduped. The token
/// is the name's first hyphen token, so `a-b-example-lane` does not match
/// the suffix `example-lane`.
pub(crate) fn mention_candidates<'a>(names: &[&'a str], suffix: &str) -> Vec<&'a str> {
    if suffix.is_empty() {
        return Vec::new();
    }
    let mut found = BTreeSet::new();
    for name in names {
        if let Some((token, rest)) = name.split_once('-') {
            if !token.is_empty() && rest == suffix {
                found.insert(*name);
            }
        }
    }
    found.into_iter().collect()
}

/// The candidates a mention bind may reconstruct. The labelled form counts
/// as its exact `label-suffix` candidate only; the bare form considers every
/// `token-suffix` candidate.
pub(crate) fn mention_bind_candidates<'a>(
    names: &[&'a str],
    mention: &MentionBind,
) -> Vec<&'a str> {
    match mention.reconstructed_name() {
        // The exact reconstructed name counts even when the label itself
        // contains a hyphen, so it is not the name's first token.
        Some(exact) => {
            let mut found = BTreeSet::new();
            for name in names {
                if *name == exact {
                    found.insert(*name);
                }
            }
            found.into_iter().collect()
        }
        None => mention_candidates(names, &mention.suffix),
    }
}

/// What the bridge's user directory said about the candidates' first tokens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MentionVerification {
    /// The directory answered: these candidate names' first tokens resolve
    /// to the mentioned user, so each is a verified mention-username.
    Verified(Vec<String>),
    /// No directory answer: no transport, or every resolve failed.
    Unavailable,
}

/// Why a mention bind could not be reconstructed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MentionCollision {
    /// No registered agent matches the reconstructed name or pattern.
    NoCandidate,
    /// The directory says the mentioned user is none of the candidates'
    /// first tokens, so no candidate username reconstructs the name.
    DirectoryMismatch,
    /// More than one candidate could reconstruct the name.
    Ambiguous(Vec<String>),
}

/// The outcome of reconstructing a mention-substituted bind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MentionDecision {
    /// Bind this agent; `verified` records whether the directory confirmed
    /// its first token as the mention-username.
    Bind { name: String, verified: bool },
    /// Bind nothing and explain the collision.
    Collision { reason: MentionCollision },
}

/// Decide a mention bind from its candidates and directory verification.
///
/// The labelled form counts as its exact candidate only. Verified: exactly
/// one verified candidate binds; zero verified candidates is a directory
/// mismatch; more than one is ambiguous. Unavailable: exactly one candidate
/// binds unverified by name match; zero is no candidate; more than one is
/// ambiguous because the directory cannot decide between them.
pub(crate) fn decide_mention_bind(
    candidates: &[&str],
    mention: &MentionBind,
    verification: MentionVerification,
) -> MentionDecision {
    let exact = mention.reconstructed_name();
    let mut effective: Vec<String> = candidates
        .iter()
        .filter(|name| exact.as_deref().is_none_or(|exact| **name == exact))
        .map(|name| (*name).to_owned())
        .collect();
    effective.sort();
    effective.dedup();
    if effective.is_empty() {
        return MentionDecision::Collision {
            reason: MentionCollision::NoCandidate,
        };
    }
    match verification {
        MentionVerification::Verified(verified) => {
            let verified: BTreeSet<&str> = verified.iter().map(String::as_str).collect();
            let confirmed: Vec<String> = effective
                .into_iter()
                .filter(|name| verified.contains(name.as_str()))
                .collect();
            match confirmed.len() {
                1 => MentionDecision::Bind {
                    name: confirmed.into_iter().next().unwrap_or_default(),
                    verified: true,
                },
                0 => MentionDecision::Collision {
                    reason: MentionCollision::DirectoryMismatch,
                },
                _ => MentionDecision::Collision {
                    reason: MentionCollision::Ambiguous(confirmed),
                },
            }
        }
        MentionVerification::Unavailable => match effective.len() {
            1 => MentionDecision::Bind {
                name: effective.into_iter().next().unwrap_or_default(),
                verified: false,
            },
            _ => MentionDecision::Collision {
                reason: MentionCollision::Ambiguous(effective),
            },
        },
    }
}

/// The mention-username a bind reconstructed `name` from: the label when
/// Slack supplied one, else the bound name's first token.
pub(crate) fn mention_token<'a>(mention: &'a MentionBind, name: &'a str) -> &'a str {
    mention
        .label
        .as_deref()
        .unwrap_or_else(|| first_hyphen_token(name))
}

/// The ack note appended when a bind was reconstructed from a mention.
pub(crate) fn mention_bind_ack_note(
    name: &str,
    token: &str,
    suffix: &str,
    verified: bool,
) -> String {
    if verified {
        format!(
            " Note: Slack rendered @{token} as a user mention ({token} is a workspace \
             username); this bind was resolved to {name} by reconstructing the full agent \
             name as mention-username {token} + -{suffix}. Renaming the agent so its first \
             token is not a workspace username avoids the detour."
        )
    } else {
        format!(
            " Note: Slack rendered @{token} as a user mention; this bind was resolved by \
             name match; the workspace directory could not confirm the mention. The name \
             {name} was reconstructed from first token {token} + -{suffix}. Renaming the \
             agent so its first token is not a workspace username avoids the detour."
        )
    }
}

/// The reply for a mention bind that could not be reconstructed: it names
/// the reconstructed name (or pattern), the candidates, and the rename
/// workaround, and states that nothing was bound or delivered.
pub(crate) fn render_mention_collision(
    mention: &MentionBind,
    candidates: &[&str],
    reason: &MentionCollision,
) -> String {
    let mut out = match &mention.label {
        Some(token) => format!(
            "Slack rendered @{token} as a user mention of <@{}>, so the bridge received \
             the bind as one token with the mention substituted for its first token, not \
             as the full agent name.",
            mention.user_id
        ),
        None => format!(
            "Slack rendered the name's first token as a user mention of a workspace user \
             (<@{}>), so the bridge received the bind as one token with the mention \
             substituted for its first token, not as the full agent name.",
            mention.user_id
        ),
    };
    match mention.reconstructed_name() {
        Some(name) => out.push_str(&format!(" Reconstructed name: {name}.")),
        None => out.push_str(&format!(
            " Reconstructed pattern: *-{0} (mention-username + -{0}).",
            mention.suffix
        )),
    }
    if candidates.is_empty() {
        out.push_str(" Candidates matching that suffix: none.");
    } else {
        out.push_str(&format!(
            " Candidates matching that suffix: {}.",
            candidates.join(", ")
        ));
    }
    match reason {
        MentionCollision::NoCandidate => match mention.reconstructed_name() {
            Some(_) => out.push_str(" That reconstructed name is not a registered agent."),
            None => out.push_str(" No registered agent matches the reconstructed pattern."),
        },
        MentionCollision::DirectoryMismatch => out.push_str(
            " The workspace directory says the mentioned user is none of the candidates' \
             first tokens, so no candidate username reconstructs the name.",
        ),
        MentionCollision::Ambiguous(names) => out.push_str(&format!(
            " More than one candidate could reconstruct the name ({}), so the bind is \
             ambiguous.",
            names.join(", ")
        )),
    }
    out.push_str(
        " Rename the agent so its first hyphen token is not a workspace username, then \
         try the bind again. Nothing was bound or delivered: this message was not \
         delivered to an agent.",
    );
    out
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
    /// The record's `role` mark, when it carries one (a liaison seat
    /// under the ordering policy, #2950).
    pub record_role: Option<String>,
    pub cwd: Option<String>,
    pub pane_id: Option<String>,
    pub created_at: Option<f64>,
    /// The `managed_by` edge: (agent, token, registry).
    pub managed_by: Option<(String, String, String)>,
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
    /// The designated coordinator's current name, resolved from the
    /// designation by token as `agentctl tree` resolves it.
    pub coordinator: Option<String>,
    pub host: String,
    pub agents: Vec<BangAgent>,
    /// The owner ordering facts (#2950 agentctl-tab-ordering-policy)
    /// `!who` orders roots and children by, so the chat tree agrees
    /// with `tree()` sibling order.
    pub facts: crate::tab_order::OrderFacts,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Read the registry at `registry` for a `!who` answer: the control
/// tree's readable records, its privately read designation resolved
/// by token, and its resolved `managed_by` parents
/// ([`crate::subagents::registry_tree_view`]), so the chat tree
/// mirrors `agentctl tree` — a corrupt record, a loose designation,
/// or a malformed edge (proof-less included) orders nobody here
/// either.
pub(crate) fn snapshot(registry: &Path) -> BangSnapshot {
    let host = crate::subagents::local_hostname()
        .map(|name| name.split('.').next().unwrap_or(&name).to_owned())
        .unwrap_or_else(|| "this host".to_owned());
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
    let view = crate::subagents::registry_tree_view(registry);
    let parents = view.parents;
    let mut agents: Vec<BangAgent> = view
        .agents
        .into_iter()
        .map(|record| {
            let profile = record.profile.filter(|profile| !profile.is_empty());
            // Declared first, then what the harness itself recorded (shown as the
            // default it is, #1340), then the profile, then unknown.
            let model = record
                .model
                .filter(|model| !model.is_empty())
                .or_else(|| {
                    record
                        .resolved_model
                        .as_ref()
                        .filter(|model| !model.is_empty())
                        .map(|model| format!("default ({model})"))
                })
                .or_else(|| {
                    profile
                        .as_ref()
                        .and_then(|name| profiles.get(name).cloned().flatten())
                })
                .unwrap_or_else(|| "unknown".to_owned());
            BangAgent {
                name: record.name,
                token: record.token,
                lifecycle: record.lifecycle,
                harness: record.harness,
                model,
                profile,
                record_role: record.record_role,
                cwd: Some(record.cwd),
                pane_id: record.pane_id.filter(|pane| !pane.is_empty()),
                created_at: Some(record.created_at),
                managed_by: record
                    .managed_by
                    .map(|edge| (edge.agent, edge.token, edge.registry)),
                created_by: record.created_by,
                former_tokens: record.former_tokens,
                pinned: false,
                pinned_source: "none".to_owned(),
                pinned_explicit: record.pinned_explicit,
                parent: None,
                purpose: record.purpose.filter(|purpose| !purpose.is_empty()),
            }
        })
        .collect();
    for agent in &mut agents {
        agent.parent = parents.get(&agent.name).cloned();
    }
    let coordinator = view.designated;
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
    // The ordering facts (#2950): the same key `tree` sorts siblings
    // by — token-resolved designated, liaison seats from this
    // registry's bridges and explicit marks, report counts from the
    // resolved `managed_by` parents (before the coordinator fill
    // above), and thread-pinned workers from this registry's bridges.
    let roles = crate::tab_order::profile_roles(registry);
    let candidates = crate::chat_lookup::candidates_for_registry(registry);
    let bridge_targets = candidates
        .iter()
        .map(|candidate| candidate.agent.clone())
        .collect();
    let states: Vec<std::path::PathBuf> = candidates
        .into_iter()
        .map(|candidate| candidate.state)
        .collect();
    let identities: Vec<(String, String, Vec<String>)> = agents
        .iter()
        .map(|agent| {
            (
                agent.name.clone(),
                agent.token.clone(),
                agent.former_tokens.clone(),
            )
        })
        .collect();
    let facts = crate::tab_order::OrderFacts {
        designated: coordinator.clone(),
        bridge_targets,
        liaison_marked: agents
            .iter()
            .filter(|agent| {
                crate::tab_order::liaison_marked(
                    agent.profile.as_deref(),
                    agent
                        .profile
                        .as_deref()
                        .and_then(|profile| roles.get(profile))
                        .map(String::as_str),
                    agent.record_role.as_deref(),
                )
            })
            .map(|agent| agent.name.clone())
            .collect(),
        parents,
        thread_pinned: crate::tab_order::thread_pinned_agents(&states, &identities),
    };
    BangSnapshot {
        coordinator,
        host,
        agents,
        facts,
    }
}

const MAX_WHO_AGENTS: usize = 50;

/// Render `!who`: the managed-by tree under the designated coordinator, Pinned first.
/// Roots and every node's children order by the shared ordering key
/// (#2950 agentctl-tab-ordering-policy) — lead, coordinators by
/// transitive report count, thread-pinned workers, then workers, name
/// ascending last — so the chat tree agrees with `tree()` sibling order.
/// A `managed_by` cycle is cut exactly as `tree()` cuts it: at the
/// first cycle member in record order, whose edge is dropped so it
/// hangs under the coordinator (or stands as a root), with the rest
/// of the cycle nested under it — cycle members are never left flat
/// split across the Pinned and Ephemeral sections.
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
    let counts = snapshot.facts.counts();
    // Display parents, mirroring `tree()`: the resolved parents from
    // the facts, each cycle cut at the first member the record-order
    // walk finds on it, then every remaining root hung under the
    // designated coordinator.
    let mut display_parents: BTreeMap<String, Option<String>> = snapshot
        .agents
        .iter()
        .map(|agent| {
            (
                agent.name.clone(),
                snapshot.facts.parents.get(&agent.name).cloned(),
            )
        })
        .collect();
    let mut cycle_cut: BTreeSet<String> = BTreeSet::new();
    for agent in &snapshot.agents {
        let mut walked: BTreeSet<String> = BTreeSet::from([agent.name.clone()]);
        let mut current = display_parents.get(&agent.name).cloned().flatten();
        while let Some(name) = current {
            if !walked.insert(name.clone()) {
                // Cut at the agent the walk started from only when it
                // is on the cycle; one that merely leads into a cycle
                // keeps its parent.
                if name == agent.name {
                    display_parents.insert(agent.name.clone(), None);
                    cycle_cut.insert(agent.name.clone());
                }
                break;
            }
            current = display_parents.get(&name).cloned().flatten();
        }
    }
    if let Some(root) = snapshot.coordinator.as_deref().filter(|root| {
        snapshot
            .agents
            .iter()
            .any(|agent| agent.name.as_str() == *root)
    }) {
        display_parents.insert(root.to_owned(), None);
        for (name, parent) in display_parents.iter_mut() {
            if parent.is_none() && name != root {
                *parent = Some(root.to_owned());
            }
        }
    }
    let children: BTreeMap<String, Vec<String>> = {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for agent in &snapshot.agents {
            if let Some(parent) = display_parents.get(&agent.name).cloned().flatten() {
                map.entry(parent).or_default().push(agent.name.clone());
            }
        }
        for list in map.values_mut() {
            list.sort_by(|left, right| {
                snapshot
                    .facts
                    .key_for(left, &counts)
                    .cmp(&snapshot.facts.key_for(right, &counts))
            });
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
        cycle_cut: &BTreeSet<String>,
        seen: &mut BTreeSet<String>,
        lines: &mut Vec<String>,
        shown: &mut usize,
    ) {
        if *shown >= MAX_WHO_AGENTS || !seen.insert(name.to_owned()) {
            return;
        }
        *shown += 1;
        if let Some(agent) = by_name.get(name) {
            // Nested bullets carry the managed-by tree (#1339): no
            // suffix, except where a cycle was cut, said as `tree`
            // says it.
            let mut line = format!(
                "{}- {} — {}/{} — {}",
                "  ".repeat(depth),
                agent.name,
                agent.harness,
                agent.model,
                agent.lifecycle
            );
            if cycle_cut.contains(name) {
                line.push_str(" — managed_by forms a cycle; cut here");
            }
            lines.push(line);
        }
        if let Some(kids) = children.get(name) {
            for kid in kids {
                walk(
                    kid,
                    depth + 1,
                    by_name,
                    children,
                    cycle_cut,
                    seen,
                    lines,
                    shown,
                );
            }
        }
    }
    // Section order follows the tree: pinned subtrees first, then ephemeral ones.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut ordered_roots: Vec<&BangAgent> = snapshot
        .agents
        .iter()
        .filter(|agent| display_parents.get(&agent.name).is_none_or(Option::is_none))
        .collect();
    ordered_roots.sort_by(|left, right| {
        snapshot
            .facts
            .key_for(&left.name, &counts)
            .cmp(&snapshot.facts.key_for(&right.name, &counts))
    });
    let mut pinned_lines: Vec<String> = Vec::new();
    let mut ephemeral_lines: Vec<String> = Vec::new();
    for root in &ordered_roots {
        let mut local: Vec<String> = Vec::new();
        // The 50-agent cap is global across roots, not per root.
        walk(
            &root.name, 0, &by_name, &children, &cycle_cut, &mut seen, &mut local, &mut shown,
        );
        if root.pinned {
            pinned_lines.extend(local);
        } else {
            ephemeral_lines.extend(local);
        }
    }
    // Agents whose parent chain never reached a root (a parent the
    // snapshot does not hold) still appear, flat, under their own
    // section; a cycle no longer lands here, because the cut above
    // already hung it under a root.
    let mut rest: Vec<&BangAgent> = snapshot
        .agents
        .iter()
        .filter(|agent| !seen.contains(&agent.name))
        .collect();
    rest.sort_by(|left, right| {
        snapshot
            .facts
            .key_for(&left.name, &counts)
            .cmp(&snapshot.facts.key_for(&right.name, &counts))
    });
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
            display_parents
                .get(&agent.name)
                .and_then(|parent| parent.as_deref())
                .unwrap_or("?")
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
    if shown < snapshot.agents.len() {
        out.push_str(&format!(
            "\n… and {} more — !who NAME for one agent\n",
            snapshot.agents.len() - shown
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
    // The resolved parent, never the edge's raw name: a pre-rename
    // edge resolves by token to the parent's current name, and an
    // edge that does not resolve here (a foreign registry, a token
    // no live record answers to) is said as manager-not-here, as
    // `tree` says it, rather than naming a manager this registry
    // does not hold.
    if let Some(parent) = snapshot.facts.parents.get(&agent.name) {
        out.push_str(&format!("- managed by: {parent}\n"));
    } else if let Some((manager, _, _)) = &agent.managed_by {
        out.push_str(&format!(
            "- managed by: {manager} outside this registry or stopped\n"
        ));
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
    use std::os::unix::fs::PermissionsExt;

    /// A private registry directory for one snapshot test.
    fn private_registry(label: &str) -> std::path::PathBuf {
        let registry = std::env::temp_dir().join(format!(
            "bang-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&registry);
        std::fs::create_dir_all(&registry).unwrap();
        std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o700)).unwrap();
        registry
    }

    fn write_private(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// One readable record: the valid flat shape the control tree
    /// accepts, in a private agent directory, with `extra` merged in.
    fn write_record(registry: &Path, name: &str, token: &str, extra: Value) {
        let directory = registry.join("agents").join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut record = serde_json::json!({
            "schema": 1, "name": name, "token": token,
            "harness": "claude", "cwd": "/tmp", "created_at": 0,
            "lifecycle": "running", "arguments": [],
        });
        if let (Some(record), Some(extra)) = (record.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                record.insert(key.clone(), value.clone());
            }
        }
        write_private(&directory.join("agent.json"), &record.to_string());
    }

    fn write_designation(registry: &Path, name: &str, token: &str) {
        write_private(
            &registry.join("coordinator.json"),
            &serde_json::json!({
                "schema": "agentctl-coordinator/v1", "name": name,
                "token": token, "set_at": 0,
            })
            .to_string(),
        );
    }

    fn registry_text(registry: &Path) -> String {
        std::fs::canonicalize(registry)
            .unwrap()
            .display()
            .to_string()
    }

    fn shown_names(who: &str) -> Vec<&str> {
        who.lines()
            .filter_map(|line| line.trim().strip_prefix("- "))
            .filter(|rest| rest.contains(" — "))
            .map(|rest| rest.split(" — ").next().unwrap())
            .collect()
    }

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
    fn mention_bind_parses_only_a_leading_substituted_token() {
        // #2953: `!@orbit-example-lane` as Slack renders it, plus the
        // labelled and `!@<@...>` spellings of the same one-token bind.
        let bare = parse_mention_bind("!<@U0ORBIT001>-example-lane hello there")
            .expect("bare mention bind");
        assert_eq!(bare.user_id, "U0ORBIT001");
        assert_eq!(bare.label, None);
        assert_eq!(bare.suffix, "example-lane");
        assert_eq!(bare.message.as_deref(), Some("hello there"));
        assert_eq!(
            parse_bang("!<@U0ORBIT001>-example-lane hi"),
            Some(Bang::Help)
        );

        let labelled =
            parse_mention_bind("!<@U0ORBIT001|orbit>-example-lane").expect("labelled mention bind");
        assert_eq!(labelled.label.as_deref(), Some("orbit"));
        assert_eq!(labelled.suffix, "example-lane");
        assert_eq!(labelled.message, None);
        assert_eq!(
            labelled.reconstructed_name().as_deref(),
            Some("orbit-example-lane")
        );

        let at_form = parse_mention_bind("!@<@U0ORBIT001>-example-lane   spaced   out ")
            .expect("!@ mention bind");
        assert_eq!(at_form.message.as_deref(), Some("spaced   out"));
        let at_labelled = parse_mention_bind("!@<@U0ORBIT001|orbit>-example-lane hi")
            .expect("!@ labelled mention bind");
        assert_eq!(at_labelled.label.as_deref(), Some("orbit"));

        let multiline = parse_mention_bind("!<@U0ORBIT001>-example-lane hello\nthere")
            .expect("multiline message");
        assert_eq!(multiline.message.as_deref(), Some("hello\nthere"));

        // No hyphen suffix: a standalone mention, not part of a longer
        // `!@` token, so it behaves as a mention and never binds.
        assert_eq!(parse_mention_bind("!<@U0ORBIT001>"), None);
        assert_eq!(parse_mention_bind("!<@U0ORBIT001> hello"), None);
        assert_eq!(parse_mention_bind("!<@U0ORBIT001>-"), None);
        assert_eq!(parse_mention_bind("!<@U0ORBIT001> -example-lane hi"), None);
        assert_eq!(parse_mention_bind("<@U0ORBIT001> hello team"), None);
        assert_eq!(parse_mention_bind("<@U0ORBIT001>-example-lane hi"), None);

        // Plain and non-leading forms are not mention binds.
        assert_eq!(parse_mention_bind("!@orbit-example-lane hi"), None);
        assert_eq!(
            parse_mention_bind("hello !<@U0ORBIT001>-example-lane"),
            None
        );
        assert_eq!(parse_mention_bind(" !<@U0ORBIT001>-example-lane"), None);
        assert_eq!(parse_mention_bind("!who"), None);
        // A labelled form whose reconstruction cannot be an agent name.
        assert_eq!(
            parse_mention_bind("!<@U0ORBIT001|Orbit>-example-lane hi"),
            None
        );
        assert_eq!(parse_mention_bind("!<@U0ORBIT001|>-example-lane hi"), None);
        assert_eq!(parse_mention_bind("!<@>-example-lane hi"), None);
    }

    #[test]
    fn mention_candidates_match_the_first_token_only() {
        let names = [
            "other-example-lane",
            "orbit-example-lane",
            "orbit-other",
            "a-b-example-lane",
            "example-lane",
            "orbit-example-lane",
            "-example-lane",
        ];
        assert_eq!(
            mention_candidates(&names, "example-lane"),
            ["orbit-example-lane", "other-example-lane"]
        );
        assert_eq!(
            mention_candidates(&["a-lane", "b-lane"], "lane"),
            ["a-lane", "b-lane"]
        );
        assert!(mention_candidates(&names, "").is_empty());
        assert!(mention_candidates(&names, "missing").is_empty());

        let labelled = parse_mention_bind("!<@U0ORBIT001|orbit>-example-lane hi").unwrap();
        assert_eq!(
            mention_bind_candidates(&names, &labelled),
            ["orbit-example-lane"],
            "the labelled form counts as its exact candidate only"
        );
        let bare = parse_mention_bind("!<@U0ORBIT001>-example-lane hi").unwrap();
        assert_eq!(
            mention_bind_candidates(&names, &bare),
            ["orbit-example-lane", "other-example-lane"]
        );
        // A hyphenated label reconstructs its exact name even though the
        // label is not the name's first token.
        let hyphen_labelled =
            parse_mention_bind("!<@U0ORBIT001|orbit-foo>-example-lane hi").unwrap();
        assert_eq!(
            mention_bind_candidates(
                &["orbit-foo-example-lane", "orbit-example-lane"],
                &hyphen_labelled
            ),
            ["orbit-foo-example-lane"]
        );
        assert_eq!(
            mention_token(&hyphen_labelled, "orbit-foo-example-lane"),
            "orbit-foo"
        );
    }

    #[test]
    fn mention_decision_reconstructs_username_plus_suffix() {
        let bare = parse_mention_bind("!<@U0ORBIT001>-example-lane hi").unwrap();
        let both = ["orbit-example-lane", "other-example-lane"];

        // The directory verifies `orbit` as the mention-username, so the
        // reconstructed name orbit + -example-lane binds.
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                MentionVerification::Verified(vec!["orbit-example-lane".to_owned()]),
            ),
            MentionDecision::Bind {
                name: "orbit-example-lane".to_owned(),
                verified: true
            }
        );
        assert_eq!(
            decide_mention_bind(&both, &bare, MentionVerification::Verified(Vec::new())),
            MentionDecision::Collision {
                reason: MentionCollision::DirectoryMismatch
            }
        );
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                MentionVerification::Verified(vec![
                    "orbit-example-lane".to_owned(),
                    "other-example-lane".to_owned(),
                ]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::Ambiguous(vec![
                    "orbit-example-lane".to_owned(),
                    "other-example-lane".to_owned(),
                ])
            }
        );
        assert_eq!(
            decide_mention_bind(
                &["orbit-example-lane"],
                &bare,
                MentionVerification::Unavailable
            ),
            MentionDecision::Bind {
                name: "orbit-example-lane".to_owned(),
                verified: false
            }
        );
        assert_eq!(
            decide_mention_bind(&[], &bare, MentionVerification::Unavailable),
            MentionDecision::Collision {
                reason: MentionCollision::NoCandidate
            }
        );
        assert_eq!(
            decide_mention_bind(&both, &bare, MentionVerification::Unavailable),
            MentionDecision::Collision {
                reason: MentionCollision::Ambiguous(vec![
                    "orbit-example-lane".to_owned(),
                    "other-example-lane".to_owned(),
                ])
            }
        );

        // Label exactness: other candidates neither bind nor make it
        // ambiguous, and verifying only the other candidate is a mismatch.
        let labelled = parse_mention_bind("!<@U0ORBIT001|orbit>-example-lane hi").unwrap();
        assert_eq!(
            decide_mention_bind(&both, &labelled, MentionVerification::Unavailable),
            MentionDecision::Bind {
                name: "orbit-example-lane".to_owned(),
                verified: false
            }
        );
        assert_eq!(
            decide_mention_bind(
                &both,
                &labelled,
                MentionVerification::Verified(vec!["other-example-lane".to_owned()]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::DirectoryMismatch
            }
        );
        assert_eq!(
            decide_mention_bind(
                &["other-example-lane"],
                &labelled,
                MentionVerification::Unavailable
            ),
            MentionDecision::Collision {
                reason: MentionCollision::NoCandidate
            }
        );

        let verified_note =
            mention_bind_ack_note("orbit-example-lane", "orbit", "example-lane", true);
        assert!(
            verified_note.contains("Slack rendered @orbit as a user mention"),
            "{verified_note}"
        );
        assert!(
            verified_note.contains("orbit is a workspace username"),
            "{verified_note}"
        );
        assert!(
            verified_note.contains("resolved to orbit-example-lane"),
            "{verified_note}"
        );
        assert!(
            verified_note.contains("mention-username orbit + -example-lane"),
            "{verified_note}"
        );
        let unverified_note =
            mention_bind_ack_note("orbit-example-lane", "orbit", "example-lane", false);
        assert!(
            unverified_note.contains(
                "resolved by name match; the workspace directory could not confirm the mention"
            ),
            "{unverified_note}"
        );

        // An unknown reconstructed agent is refused by name.
        let unknown = parse_mention_bind("!<@U0ORBIT001|orbit>-nope-lane hi").unwrap();
        let refusal = render_mention_collision(&unknown, &[], &MentionCollision::NoCandidate);
        assert!(
            refusal.contains("Reconstructed name: orbit-nope-lane"),
            "{refusal}"
        );
        assert!(refusal.contains("not a registered agent"), "{refusal}");
        assert!(
            refusal.contains("Nothing was bound or delivered"),
            "{refusal}"
        );
        assert!(
            refusal
                .contains("Rename the agent so its first hyphen token is not a workspace username"),
            "{refusal}"
        );

        let ambiguous = render_mention_collision(
            &bare,
            &both,
            &MentionCollision::Ambiguous(vec![
                "orbit-example-lane".to_owned(),
                "other-example-lane".to_owned(),
            ]),
        );
        assert!(ambiguous.contains("<@U0ORBIT001>"), "{ambiguous}");
        assert!(
            ambiguous.contains("orbit-example-lane, other-example-lane"),
            "{ambiguous}"
        );
        assert!(
            ambiguous.contains("Nothing was bound or delivered"),
            "{ambiguous}"
        );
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
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: parent.map(|p| (p.to_owned(), format!("t-{p}"), String::new())),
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
            facts: crate::tab_order::OrderFacts {
                designated: Some("coordb".to_owned()),
                parents: BTreeMap::from([
                    ("lieutenant".to_owned(), "coordb".to_owned()),
                    ("worker".to_owned(), "lieutenant".to_owned()),
                ]),
                ..Default::default()
            },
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
        let registry = private_registry("who-model");
        std::fs::write(
            registry.join("profiles.json"),
            r#"{"profiles": {"prof": {"model": "profile-model"}}}"#,
        )
        .unwrap();
        for (name, token, extra) in [
            (
                "w-declared",
                "t1",
                serde_json::json!({"model": "declared-1", "resolved_model": "resolved-x", "profile": "prof"}),
            ),
            (
                "w-resolved",
                "t2",
                serde_json::json!({"resolved_model": "resolved-1", "profile": "prof"}),
            ),
            ("w-profile", "t3", serde_json::json!({"profile": "prof"})),
            ("w-bare", "t4", serde_json::json!({})),
        ] {
            write_record(&registry, name, token, extra);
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
    fn who_orders_roots_and_children_by_the_shared_ordering_key() {
        // #2950 agentctl-tab-ordering-policy: `!who` orders by the
        // shared key, not by name — lead, coordinators by transitive
        // report count, thread-pinned workers, then workers — on a
        // fixture where name order differs from key order at every
        // level. The designated coordinator resolves by token: the
        // designation names an old name no live agent carries.
        let registry = private_registry("who-order");
        let registry_text = registry_text(&registry);
        let write_agent = |name: &str, token: &str, parent: Option<(&str, &str)>| {
            let mut extra = serde_json::json!({"model": "opus"});
            if let Some((parent_name, parent_token)) = parent {
                extra["managed_by"] = serde_json::json!({
                    "agent": parent_name, "registry": registry_text,
                    "token": parent_token, "proof": "assigned",
                });
            }
            write_record(&registry, name, token, extra);
        };
        write_agent("mm-lead", "t-lead", None);
        write_agent("zz-liaison", "t-liaison", Some(("mm-lead", "t-lead")));
        write_agent("mm-sub-big", "t-sub-big", Some(("mm-lead", "t-lead")));
        write_agent("zz-leaf1", "t-leaf1", Some(("mm-sub-big", "t-sub-big")));
        write_agent("zz-leaf2", "t-leaf2", Some(("mm-sub-big", "t-sub-big")));
        write_agent("aa-sub-small", "t-sub-small", Some(("mm-lead", "t-lead")));
        write_agent(
            "aa-leaf-small",
            "t-leaf-small",
            Some(("aa-sub-small", "t-sub-small")),
        );
        write_agent("zz-pinned", "t-pinned", Some(("mm-lead", "t-lead")));
        write_agent("aa-ended", "t-ended", Some(("mm-lead", "t-lead")));
        write_agent("aa-worker", "t-worker", Some(("mm-lead", "t-lead")));
        // The designation names the lead's old name; its token resolves
        // to `mm-lead`.
        write_designation(&registry, "zz-old-lead", "t-lead");
        // One bridge of this registry targeting the liaison, pinning
        // `zz-pinned` with an active binding; the ended binding pins
        // nobody.
        let mut config = crate::chat_runtime::tests::config();
        config.agent_name = "zz-liaison".to_owned();
        let state = crate::chat_runtime::BridgeState::initialize(
            &registry.join("bridges").join("slack"),
            config,
        )
        .unwrap();
        let binding = |thread: &str, name: &str, token: &str, state_name: &str| ThreadBinding {
            channel_id: "c1".to_owned(),
            thread_id: thread.to_owned(),
            agent_name: name.to_owned(),
            agent_token: token.to_owned(),
            root_message_id: format!("m-{thread}"),
            opened_at_millis: 1,
            state: state_name.to_owned(),
            ended_reason: (state_name == "ended").then(|| "agent-stopped".to_owned()),
            parent_notice_id: format!("chat-bind-{thread}"),
            parent_notified: true,
        };
        state
            .save_thread_bindings(&[
                binding("t1", "zz-pinned", "t-pinned", "active"),
                binding("t2", "aa-ended", "t-ended", "ended"),
            ])
            .unwrap();

        let snap = snapshot(&registry);
        assert_eq!(snap.coordinator.as_deref(), Some("mm-lead"));
        let who = render_who(&snap);
        assert!(who.contains("Sub-agents of mm-lead"), "{who}");
        assert_eq!(
            shown_names(&who),
            [
                "mm-lead",
                "zz-liaison",
                "mm-sub-big",
                "zz-leaf1",
                "zz-leaf2",
                "aa-sub-small",
                "aa-leaf-small",
                "zz-pinned",
                "aa-ended",
                "aa-worker",
            ],
            "{who}"
        );
        // An invalid designation schema designates nobody.
        write_private(
            &registry.join("coordinator.json"),
            &serde_json::json!({
                "schema": "agentctl-coordinator/v2", "name": "mm-lead",
                "token": "t-lead", "set_at": 0,
            })
            .to_string(),
        );
        assert_eq!(snapshot(&registry).coordinator, None);
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_loose_or_linked_designation_does_not_lead() {
        // #2950 re-review: the designation is read privately, as the
        // control tree reads it, so a loose-permission or symlinked
        // `coordinator.json` designates nobody in `!who` either.
        let registry = private_registry("who-loose-designation");
        write_record(&registry, "lead", "t-lead", serde_json::json!({}));
        write_record(
            &registry,
            "worker",
            "t-worker",
            serde_json::json!({"managed_by": {
                "agent": "lead", "registry": registry_text(&registry),
                "token": "t-lead", "proof": "assigned",
            }}),
        );
        write_designation(&registry, "lead", "t-lead");
        let snap = snapshot(&registry);
        assert_eq!(snap.coordinator.as_deref(), Some("lead"));
        assert_eq!(snap.facts.designated.as_deref(), Some("lead"));

        let designation = registry.join("coordinator.json");
        std::fs::set_permissions(&designation, std::fs::Permissions::from_mode(0o644)).unwrap();
        let snap = snapshot(&registry);
        assert_eq!(snap.coordinator, None, "a loose designation leads nobody");
        assert_eq!(snap.facts.designated, None);
        let who = render_who(&snap);
        assert!(
            who.contains("Sub-agents of (no coordinator designated)"),
            "{who}"
        );

        // A symlinked designation is refused the same way, even when
        // it points at a private file carrying a valid designation.
        let target = registry.join("designation-target.json");
        write_private(
            &target,
            &serde_json::json!({
                "schema": "agentctl-coordinator/v1", "name": "lead",
                "token": "t-lead", "set_at": 0,
            })
            .to_string(),
        );
        std::fs::remove_file(&designation).unwrap();
        std::os::unix::fs::symlink(&target, &designation).unwrap();
        assert_eq!(snapshot(&registry).coordinator, None);

        std::fs::remove_file(&designation).unwrap();
        write_designation(&registry, "lead", "t-lead");
        assert_eq!(snapshot(&registry).coordinator.as_deref(), Some("lead"));
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_counts_only_readable_records_and_well_formed_edges() {
        // #2950 re-review: `!who` facts read the control tree's
        // readable records and full edge validation. A corrupt-token
        // leaf is no agent here and reports to nobody; a proof-less
        // edge resolves to no parent, so neither inflates `sub`'s
        // report count or ranks it above its one true report.
        let registry = private_registry("who-corrupt");
        let registry_text = registry_text(&registry);
        let edge = |parent: &str, token: &str| {
            serde_json::json!({"managed_by": {
                "agent": parent, "registry": registry_text,
                "token": token, "proof": "assigned",
            }})
        };
        write_record(&registry, "lead", "t-lead", serde_json::json!({}));
        write_record(&registry, "sub", "t-sub", edge("lead", "t-lead"));
        write_record(&registry, "leaf", "t-leaf", edge("sub", "t-sub"));
        write_record(
            &registry,
            "corrupt-leaf",
            "Bad Token!",
            edge("sub", "t-sub"),
        );
        write_record(
            &registry,
            "proofless-leaf",
            "t-proofless",
            serde_json::json!({"managed_by": {
                "agent": "sub", "registry": registry_text, "token": "t-sub",
            }}),
        );
        write_designation(&registry, "lead", "t-lead");

        let snap = snapshot(&registry);
        let names: Vec<&str> = snap
            .agents
            .iter()
            .map(|agent| agent.name.as_str())
            .collect();
        assert_eq!(names, ["lead", "leaf", "proofless-leaf", "sub"]);
        assert_eq!(
            snap.facts.parents,
            BTreeMap::from([
                ("leaf".to_owned(), "sub".to_owned()),
                ("sub".to_owned(), "lead".to_owned()),
            ])
        );
        let counts = snap.facts.counts();
        assert_eq!(counts["sub"].direct, 1, "only the true report counts");
        assert_eq!(counts["sub"].transitive, 1);
        assert_eq!(counts["lead"].transitive, 2);
        let who = render_who(&snap);
        assert_eq!(
            shown_names(&who),
            ["lead", "sub", "leaf", "proofless-leaf"],
            "{who}"
        );
        let one = render_who_one(&snap, "proofless-leaf");
        assert!(
            one.contains("- managed by: lead (designated coordinator)"),
            "{one}"
        );
        let missing = render_who_one(&snap, "corrupt-leaf");
        assert!(
            missing.contains("No agent named \"corrupt-leaf\""),
            "{missing}"
        );
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_cycle_is_cut_as_the_tree_cuts_it() {
        // #2950 round 3: a `managed_by` cycle is cut at its first
        // member in record order, as `tree()` cuts it, and the rest
        // of the cycle nests under the cut member — never left flat
        // in a rest list, in the shared ordering key's order
        // throughout.
        let agent = |name: &str, parent: &str| BangAgent {
            name: name.to_owned(),
            token: format!("t-{name}"),
            lifecycle: "running".to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: Some((parent.to_owned(), format!("t-{parent}"), String::new())),
            created_by: None,
            former_tokens: Vec::new(),
            pinned: true,
            pinned_source: "explicit".to_owned(),
            pinned_explicit: Some(true),
            parent: Some(parent.to_owned()),
            purpose: None,
        };
        let snapshot = BangSnapshot {
            coordinator: None,
            host: "devbig014".to_owned(),
            agents: vec![
                agent("aa-small", "bb-mid"),
                agent("bb-mid", "aa-small"),
                agent("mm-mid", "zz-big"),
                agent("yy-leaf1", "zz-big"),
                agent("yy-leaf2", "zz-big"),
                agent("zz-big", "mm-mid"),
            ],
            facts: crate::tab_order::OrderFacts {
                parents: BTreeMap::from([
                    ("aa-small".to_owned(), "bb-mid".to_owned()),
                    ("bb-mid".to_owned(), "aa-small".to_owned()),
                    ("mm-mid".to_owned(), "zz-big".to_owned()),
                    ("yy-leaf1".to_owned(), "zz-big".to_owned()),
                    ("yy-leaf2".to_owned(), "zz-big".to_owned()),
                    ("zz-big".to_owned(), "mm-mid".to_owned()),
                ]),
                ..Default::default()
            },
        };
        let who = render_who(&snapshot);
        assert_eq!(
            shown_names(&who),
            ["mm-mid", "zz-big", "yy-leaf1", "yy-leaf2", "aa-small", "bb-mid"],
            "{who}"
        );
        // Each cycle is cut at its first member in the snapshot's
        // record order (`aa-small`, `mm-mid`), said as `tree` says
        // it, and the roots order by the shared key: `mm-mid`'s
        // tree (three transitive reports) before `aa-small`'s (one).
        assert!(
            who.contains("- mm-mid — claude/opus — running — managed_by forms a cycle; cut here"),
            "{who}"
        );
        assert!(who.contains("  - zz-big — claude/opus — running"), "{who}");
        assert!(
            who.contains("    - yy-leaf1 — claude/opus — running"),
            "{who}"
        );
        assert!(
            who.contains("- aa-small — claude/opus — running — managed_by forms a cycle; cut here"),
            "{who}"
        );
        assert!(who.contains("  - bb-mid — claude/opus — running"), "{who}");
        assert!(!who.contains("managed by zz-big"), "{who}");
    }

    #[test]
    fn who_snapshot_cycle_hangs_under_the_coordinator() {
        // #2950 round 3, through `snapshot()` on real records: a
        // cycle between two subcoords hangs under the designated
        // coordinator as one nested tree in the Pinned section, cut
        // at the first cycle member in record order, exactly as
        // `tree()` presents it.
        let registry = private_registry("who-cycle");
        let registry_text = registry_text(&registry);
        let write_agent = |name: &str, token: &str, parent: Option<(&str, &str)>| {
            let mut extra = serde_json::json!({"model": "opus"});
            if let Some((parent_name, parent_token)) = parent {
                extra["managed_by"] = serde_json::json!({
                    "agent": parent_name, "registry": registry_text,
                    "token": parent_token, "proof": "assigned",
                });
            }
            write_record(&registry, name, token, extra);
        };
        write_agent("lead", "t-lead", None);
        write_agent("aa-cycle", "t-aa", Some(("bb-cycle", "t-bb")));
        write_agent("bb-cycle", "t-bb", Some(("aa-cycle", "t-aa")));
        write_agent("mm-leaf", "t-mm", Some(("bb-cycle", "t-bb")));
        write_designation(&registry, "lead", "t-lead");

        let snap = snapshot(&registry);
        // The facts keep the resolved cycle; only the render cuts it.
        assert_eq!(
            snap.facts.parents,
            BTreeMap::from([
                ("aa-cycle".to_owned(), "bb-cycle".to_owned()),
                ("bb-cycle".to_owned(), "aa-cycle".to_owned()),
                ("mm-leaf".to_owned(), "bb-cycle".to_owned()),
            ])
        );
        let who = render_who(&snap);
        assert_eq!(
            shown_names(&who),
            ["lead", "aa-cycle", "bb-cycle", "mm-leaf"],
            "{who}"
        );
        assert!(
            who.contains(
                "  - aa-cycle — claude/opus — running — managed_by forms a cycle; cut here"
            ),
            "{who}"
        );
        assert!(
            who.contains("    - bb-cycle — claude/opus — running"),
            "{who}"
        );
        assert!(
            who.contains("      - mm-leaf — claude/opus — running"),
            "{who}"
        );
        assert!(who.contains("**Ephemeral:**\n- (none)"), "{who}");
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_one_shows_the_resolved_parent_or_manager_not_here() {
        // #2950 round 3: `!who NAME` shows the parent the edge
        // resolves to, never the edge's raw name — a pre-rename edge
        // names the parent's current name, and an edge into a
        // foreign registry or to a token no live record answers to
        // is manager-not-here.
        let registry = private_registry("who-one-resolved");
        let registry_text = registry_text(&registry);
        write_record(&registry, "lead", "t-lead", serde_json::json!({}));
        write_record(
            &registry,
            "new-parent",
            "t-new-parent",
            serde_json::json!({"former_tokens": ["t-old-parent"]}),
        );
        let write_child = |name: &str, token: &str, edge: Value| {
            write_record(
                &registry,
                name,
                token,
                serde_json::json!({"managed_by": edge}),
            );
        };
        write_child(
            "renamed-child",
            "t-renamed",
            serde_json::json!({
                "agent": "old-parent", "registry": registry_text,
                "token": "t-old-parent", "proof": "assigned",
            }),
        );
        write_child(
            "foreign-child",
            "t-foreign",
            serde_json::json!({
                "agent": "lead", "registry": "/elsewhere-registry",
                "token": "t-lead", "proof": "assigned",
            }),
        );
        write_child(
            "unmatched-child",
            "t-unmatched",
            serde_json::json!({
                "agent": "lead", "registry": registry_text,
                "token": "t-gone", "proof": "assigned",
            }),
        );
        write_designation(&registry, "lead", "t-lead");

        let snap = snapshot(&registry);
        assert_eq!(
            snap.facts.parents.get("renamed-child").map(String::as_str),
            Some("new-parent")
        );
        let renamed = render_who_one(&snap, "renamed-child");
        assert!(renamed.contains("- managed by: new-parent\n"), "{renamed}");
        assert!(!renamed.contains("old-parent"), "{renamed}");
        for name in ["foreign-child", "unmatched-child"] {
            let one = render_who_one(&snap, name);
            assert!(
                one.contains("- managed by: lead outside this registry or stopped\n"),
                "{name}: {one}"
            );
            assert!(!one.contains("- managed by: lead\n"), "{name}: {one}");
        }
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_cap_is_global_across_roots() {
        // #2950 round 3: the 50-agent cap counts across every root,
        // not per root, and the footer counts exactly the agents
        // the cap withheld.
        let agents: Vec<BangAgent> = (0..55)
            .map(|index| BangAgent {
                name: format!("worker-{index:02}"),
                token: format!("t-{index:02}"),
                lifecycle: "running".to_owned(),
                harness: "claude".to_owned(),
                model: "opus".to_owned(),
                profile: None,
                record_role: None,
                cwd: None,
                pane_id: None,
                created_at: None,
                managed_by: None,
                created_by: None,
                former_tokens: Vec::new(),
                pinned: true,
                pinned_source: "explicit".to_owned(),
                pinned_explicit: Some(true),
                parent: None,
                purpose: None,
            })
            .collect();
        let snapshot = BangSnapshot {
            coordinator: None,
            host: "devbig014".to_owned(),
            agents,
            facts: crate::tab_order::OrderFacts::default(),
        };
        let who = render_who(&snapshot);
        let shown = shown_names(&who);
        assert_eq!(shown.len(), MAX_WHO_AGENTS, "{who}");
        assert_eq!(shown.first().copied(), Some("worker-00"), "{who}");
        assert_eq!(shown.last().copied(), Some("worker-49"), "{who}");
        assert!(
            who.contains("… and 5 more — !who NAME for one agent"),
            "{who}"
        );
    }

    #[test]
    fn who_roots_order_by_the_shared_ordering_key() {
        // #2950: with no designated coordinator, roots order by the
        // shared key too — a coordinator root (reports in the
        // `managed_by` tree) before a thread-pinned root before a
        // worker root — not by name.
        let agent = |name: &str, parent: Option<&str>| BangAgent {
            name: name.to_owned(),
            token: format!("t-{name}"),
            lifecycle: "running".to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: parent.map(|p| (p.to_owned(), format!("t-{p}"), String::new())),
            created_by: None,
            former_tokens: Vec::new(),
            pinned: true,
            pinned_source: "explicit".to_owned(),
            pinned_explicit: Some(true),
            parent: parent.map(str::to_owned),
            purpose: None,
        };
        let snapshot = BangSnapshot {
            coordinator: None,
            host: "devbig014".to_owned(),
            agents: vec![
                agent("mm-worker-root", None),
                agent("aa-pinned-root", None),
                agent("aa-leaf", Some("zz-coord-root")),
                agent("zz-coord-root", None),
            ],
            facts: crate::tab_order::OrderFacts {
                parents: BTreeMap::from([("aa-leaf".to_owned(), "zz-coord-root".to_owned())]),
                thread_pinned: BTreeSet::from(["aa-pinned-root".to_owned()]),
                ..Default::default()
            },
        };
        let who = render_who(&snapshot);
        let shown: Vec<&str> = who
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- "))
            .filter(|rest| rest.contains(" — "))
            .map(|rest| rest.split(" — ").next().unwrap())
            .collect();
        assert_eq!(
            shown,
            [
                "zz-coord-root",
                "aa-leaf",
                "aa-pinned-root",
                "mm-worker-root"
            ],
            "{who}"
        );
    }

    #[test]
    fn near_matches_prefers_prefixes() {
        let names = ["coordb", "mu-bang", "mu-sq", "hands"];
        assert_eq!(near_matches(&names, "mu-"), vec!["mu-bang", "mu-sq"]);
        assert_eq!(near_matches(&names, "hand"), vec!["hands"]);
        assert!(near_matches(&names, "zzzz").is_empty());
    }
}
