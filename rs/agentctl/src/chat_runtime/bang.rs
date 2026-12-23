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
- `!who` — the current agent's nested sub-team alone: a bound thread's agent, or this channel's agent when no thread is bound, with nothing above or beside it. Placement follows the control tree, so a lane whose manager edge does not resolve still hangs under the designated coordinator, while an authorized manager cycle nests from the member the derivation cut it at, with no header of its own. `· pinned` marks persistent lanes, `· departing` a lane a stop route owns, and `· finished (KIND)` after it a lane whose finished stamp stands; managers carry report counts; status is running, idle, staged, stalled, failed, stopped, or unverified; large sub-teams collapse per subtree\n\
- `!who NAME` — one agent in detail with its sub-team, `- finished: KIND` where a stamp stands, saying why an unusable manager edge did not count (noted when outside this thread's team); use it to expand a collapsed manager\n\
- `!@NAME <message>` — open a new thread bound to NAME and send it <message>; later messages in that thread go to NAME; a new thread for NAME ends its other direct threads, which are told where the new one is (if Slack turns the start of @NAME into a user mention, the bridge reconstructs the name or explains why it cannot)\n\
- `!end` — in a bound thread, end the binding; later messages there go to the coordinator\n\
- `!nobots` anywhere in a message — the bots leave that message alone: no request, no reaction and no reply, whoever sent it, in a bound thread and on a rescan too. It counts as its own token, so `!nobots.` counts and `!nobotsx` doesn't, and quotes or code around it don't change that\n\
\n\
Talk to the coordinator by writing normally.\n\
No command handy? Just ask your coordinator in plain words (e.g. \"open a thread with liteinst\") and it will open the thread for you.";

/// The outbound operation ID for one bridge-posted `!` answer: deterministic from the
/// command message, so a provider replay reuses it and the helper dedupes the post.
pub(crate) fn bang_operation_id(channel_id: &str, message_id: &str) -> String {
    operation_id_with_prefix(b"chat-bang\0", channel_id, message_id)
}

/// The outbound operation ID for one mention-collision reply (#2953). Namespaced
/// apart from [`bang_operation_id`] so the same message's ordinary `!` answer
/// (for example a help post a pre-#2953 bridge already queued) and its
/// collision post never share an ID: sharing one would let the earlier post's
/// durable record suppress the collision post as a replay.
pub(crate) fn mention_collision_operation_id(channel_id: &str, message_id: &str) -> String {
    operation_id_with_prefix(b"chat-bang-mention-collision\0", channel_id, message_id)
}

fn operation_id_with_prefix(prefix: &[u8], channel_id: &str, message_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(prefix);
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

/// One bridge notice saved with the binding change that owes it
/// (#2818 agentctl-rename-binding-guard, #2839 agentctl-bind-guard).
/// The binding file is replaced atomically, so a crash between that
/// save and queueing the post cannot lose the notice: every flush
/// regenerates the exact post from this source, and the source is
/// cleared only after the provider accepts it. `key` names the
/// transaction that owed it (a rename journal, or one ending), so a
/// later rename never mistakes an earlier rename's notice for its own.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingBindingNotice {
    /// Transaction identity, such as `rename:<journal id>`.
    pub key: String,
    /// Deterministic outbound operation ID of the notice post.
    pub operation_id: String,
    /// Exact stored notice body, before the central bridge tag.
    pub body: String,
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
    /// The thread that replaced this one, when `ended_reason` is `replaced`
    /// (#2713). Durable so a notice lost between the binding save and its
    /// queueing can be regenerated exactly once at flush time. Older
    /// readers ignore the key and it is absent on bindings they wrote,
    /// so an older bridge's resave of the bindings file drops this
    /// source (and the body below) with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
    /// The exact notice body queued for this replacement, stored so
    /// regeneration after a config change reproduces it byte-for-byte
    /// (and with it the same deterministic operation ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_notice_body: Option<String>,
    /// Who opened the binding (#2839 agentctl-bind-guard): `owner-bang`
    /// for the owner's `!@NAME`, `owner-terminal` for a proved owner
    /// terminal, `agent:<name>` for a proved agent caller, or
    /// `unproved-caller`. Advisory display data only: an older reader
    /// ignores the key and an older writer drops it on rewrite, so no
    /// routing or guard decision ever reads it. Absent on bindings
    /// written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_by: Option<String>,
    /// The notice this binding's latest rename or ending still owes,
    /// saved in the same atomic rewrite as that change. An older
    /// reader ignores the key and an older writer drops it on rewrite,
    /// exactly as for the replaced-notice source above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_notice: Option<PendingBindingNotice>,
    /// When the ending was durably recorded, Unix milliseconds
    /// (#3056 chat-binding-health). Advisory display history only:
    /// older rows and rows an older writer rewrote lack it, so no
    /// routing, guard, notice, or repair decision ever reads it.
    /// A sweep time is when the bridge ended the row, not when the
    /// agent stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_millis: Option<u64>,
    /// The thread that superseded this one (#3056), kept after the
    /// replaced notice is sent. Separate from `replaced_by`, which
    /// is notice-owed state and is cleared once that notice no
    /// longer needs regeneration. Advisory like `ended_at_millis`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by_thread_id: Option<String>,
}

/// Whether `body` is a #2713 replaced-thread notice (the one post a
/// flush delivers only for its thread's newest binding, and always
/// last in its thread).
pub(crate) fn is_replaced_notice(body: &str) -> bool {
    body.starts_with("This direct session with ")
        && body.contains(" ended because a new thread was started: ")
}

impl ThreadBinding {
    /// Whether owner messages in this thread route to the bound agent.
    pub fn is_active(&self) -> bool {
        self.state == "active"
    }

    /// Record one ending and its advisory time together, so the
    /// caller saves both in the same atomic bindings rewrite.
    /// Callers end only active rows, so a rerun never restamps an
    /// ending an earlier write recorded.
    pub(crate) fn mark_ended(&mut self, reason: &str, at_millis: u64) {
        self.state = "ended".to_owned();
        self.ended_reason = Some(reason.to_owned());
        self.ended_at_millis = Some(at_millis);
    }
}

/// The parent notice for one new bound thread (#917): sent once, by queue ID.
pub(crate) fn parent_notice_body(binding: &ThreadBinding, bridge_state_dir: &Path) -> String {
    format!(
        "[agentctl chat bridge] NOTICE: The owner is talking directly to {} in a bound Slack thread.\n\
         You are not in that loop. Catch up any time:\n  agentctl read {}\n  \
         agentctl chat thread --bridge-state {} --thread {}\n\
         This notice is sent once per binding.",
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
/// word after the hyphen and must be nonempty. Parsing is loose about the
/// label: a labelled form whose reconstructed `label-suffix` is not a valid
/// agent name still parses, so the decision can refuse it by its
/// reconstructed name instead of falling through to generic help. The suffix
/// is validated later by candidate matching (an unmatched suffix yields a
/// collision reply, not a silent fall-through), so only an empty or
/// whitespace-containing suffix is rejected here.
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
            if label.is_empty() {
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

/// The mention-username a reconstruction hypothesises for candidate `name`
/// under `suffix`: the full prefix before `-suffix` (the name minus the
/// suffix), so a hyphenated username like `a-b` is hypothesised whole for
/// `a-b-example-lane`. `None` when `name` does not end in `-suffix` with a
/// nonempty prefix.
pub(crate) fn mention_username<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let prefix = name.strip_suffix(suffix)?.strip_suffix('-')?;
    (!prefix.is_empty()).then_some(prefix)
}

/// Registered names ending in `-suffix` with a nonempty prefix, for
/// reconstructing mention-username + suffix: sorted and deduped. The
/// hypothesised username is the full prefix, so `a-b-example-lane` matches
/// the suffix `example-lane` with username `a-b`, and a bare hyphenated
/// username reconstructs exactly like a single-token one.
pub(crate) fn mention_candidates<'a>(names: &[&'a str], suffix: &str) -> Vec<&'a str> {
    if suffix.is_empty() {
        return Vec::new();
    }
    let mut found = BTreeSet::new();
    for name in names {
        if mention_username(name, suffix).is_some() {
            found.insert(*name);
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

/// What the bridge's user directory said about one candidate's
/// mention-username (#2953).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CandidateOutcome {
    /// The directory resolved the candidate's username to the mentioned
    /// user: the candidate reconstructs the name.
    Verified,
    /// The directory answered definitively against the candidate: its
    /// username resolves to a different user, or the directory answered
    /// that the username is not a unique workspace user. The candidate is
    /// ruled out, not merely unconfirmed.
    Excluded,
    /// The directory gave no usable answer for this candidate (transport
    /// down, unsupported, transient failure, or never asked): the candidate
    /// is neither verified nor ruled out.
    Unresolved,
}

/// Per-candidate directory outcomes for one mention bind.
///
/// Verification is *complete* only when every candidate has a
/// [`CandidateOutcome::Verified`] or [`CandidateOutcome::Excluded`] answer;
/// any unresolved candidate makes it partial, and a partial verification
/// must never be read as the directory ruling candidates out. A candidate
/// missing from the outcomes counts as unresolved, so an incomplete
/// verification degrades to undecided, never to a mismatch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MentionVerification {
    pub verified: Vec<String>,
    pub excluded: Vec<String>,
    pub unresolved: Vec<String>,
}

impl MentionVerification {
    /// No directory answer for any candidate (no transport, or the
    /// transport could not be opened).
    pub(crate) fn unavailable(candidates: &[&str]) -> Self {
        Self {
            verified: Vec::new(),
            excluded: Vec::new(),
            unresolved: candidates.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// Build from one classified outcome per candidate asked.
    pub(crate) fn from_outcomes(outcomes: Vec<(String, CandidateOutcome)>) -> Self {
        let mut verification = Self::default();
        for (name, outcome) in outcomes {
            match outcome {
                CandidateOutcome::Verified => verification.verified.push(name),
                CandidateOutcome::Excluded => verification.excluded.push(name),
                CandidateOutcome::Unresolved => verification.unresolved.push(name),
            }
        }
        verification
    }

    /// Whether verification is complete for `effective`: every effective
    /// candidate has a definitive (verified or excluded) answer. Any
    /// unresolved or unanswered effective candidate makes it partial.
    pub(crate) fn is_complete_for(&self, effective: &[String]) -> bool {
        effective
            .iter()
            .all(|name| self.outcome_for(name) != CandidateOutcome::Unresolved)
    }

    fn outcome_for(&self, name: &str) -> CandidateOutcome {
        if self.verified.iter().any(|candidate| candidate == name) {
            CandidateOutcome::Verified
        } else if self.excluded.iter().any(|candidate| candidate == name) {
            CandidateOutcome::Excluded
        } else {
            // Listed unresolved, or never answered at all: either way the
            // directory has not ruled this candidate out.
            CandidateOutcome::Unresolved
        }
    }
}

/// Why a mention bind could not be reconstructed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MentionCollision {
    /// No registered agent matches the reconstructed name or pattern.
    NoCandidate,
    /// Complete verification ruled out every candidate: the directory
    /// answered for each one and none reconstructs the name.
    DirectoryMismatch,
    /// More than one candidate is verified as reconstructing the name.
    Ambiguous(Vec<String>),
    /// Verification is partial: at least one candidate is unresolved, so
    /// the directory has not decided. `verified` names any candidate
    /// already verified (an unresolved one might match too) and
    /// `excluded` any the directory ruled out.
    Undecided {
        unresolved: Vec<String>,
        verified: Vec<String>,
        excluded: Vec<String>,
    },
}

/// The outcome of reconstructing a mention-substituted bind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MentionDecision {
    /// Bind this agent. `verified` records whether the directory confirmed
    /// its username as the mention-username; an unverified bind is only
    /// ever the sole remaining candidate after excluded ones are removed,
    /// with that candidate unresolved. `excluded` names the candidates
    /// the directory ruled out on the way.
    Bind {
        name: String,
        verified: bool,
        excluded: Vec<String>,
    },
    /// Bind nothing and explain the collision.
    Collision { reason: MentionCollision },
}

/// Decide a mention bind from its candidates and per-candidate directory
/// outcomes.
///
/// Excluded candidates are removed first. Over what remains: more than one
/// verified candidate is ambiguous; exactly one verified candidate binds
/// verified only when no unresolved candidate remains (an unresolved one
/// might verify too, so that case is undecided); no verified candidate
/// with every candidate excluded is a complete directory mismatch; no
/// verified candidate whose sole remaining candidate is unresolved binds
/// unverified (the directory is genuinely unavailable for it); anything
/// else with unresolved candidates is undecided. The labelled form counts
/// as its exact candidate only.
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
    let mut verified = Vec::new();
    let mut excluded = Vec::new();
    let mut unresolved = Vec::new();
    for name in &effective {
        match verification.outcome_for(name) {
            CandidateOutcome::Verified => verified.push(name.clone()),
            CandidateOutcome::Excluded => excluded.push(name.clone()),
            CandidateOutcome::Unresolved => unresolved.push(name.clone()),
        }
    }
    if verified.len() > 1 {
        return MentionDecision::Collision {
            reason: MentionCollision::Ambiguous(verified),
        };
    }
    if let Some(name) = verified.first() {
        if unresolved.is_empty() {
            return MentionDecision::Bind {
                name: name.clone(),
                verified: true,
                excluded,
            };
        }
        return MentionDecision::Collision {
            reason: MentionCollision::Undecided {
                unresolved,
                verified,
                excluded,
            },
        };
    }
    if verification.is_complete_for(&effective) {
        // Every candidate was excluded: complete verification, and the
        // directory ruled them all out.
        return MentionDecision::Collision {
            reason: MentionCollision::DirectoryMismatch,
        };
    }
    if unresolved.len() == 1 {
        // The sole remaining candidate is unresolved: the directory is
        // genuinely unavailable for it, so bind by name match, marked
        // unverified for the ack.
        return MentionDecision::Bind {
            name: unresolved.into_iter().next().unwrap_or_default(),
            verified: false,
            excluded,
        };
    }
    MentionDecision::Collision {
        reason: MentionCollision::Undecided {
            unresolved,
            verified,
            excluded,
        },
    }
}

/// The mention-username a bind reconstructed `name` from: the label when
/// Slack supplied one, else the candidate's full prefix before the suffix.
pub(crate) fn mention_token<'a>(mention: &'a MentionBind, name: &'a str) -> &'a str {
    mention
        .label
        .as_deref()
        .or_else(|| mention_username(name, &mention.suffix))
        .unwrap_or(name)
}

/// The ack note appended when a bind was reconstructed from a mention.
///
/// The verified note may say Slack rendered `@token`, because the
/// directory confirmed the token is the mentioned user's username. The
/// unverified note must not: its token is only the sole remaining
/// candidate's hypothesised username, so it says the username is
/// unconfirmed, names the suffix match it bound, and gives the `!end`
/// recovery if that guess is wrong.
pub(crate) fn mention_bind_ack_note(
    name: &str,
    token: &str,
    suffix: &str,
    verified: bool,
    excluded: &[String],
    user_id: &str,
) -> String {
    if verified {
        format!(
            " Note: Slack rendered @{token} as a user mention ({token} is a workspace \
             username); this bind was resolved to {name} by reconstructing the full agent \
             name as mention-username {token} + -{suffix}. Renaming the agent so its name \
             does not start with a workspace username avoids the detour."
        )
    } else {
        let ruled_out = if excluded.is_empty() {
            String::new()
        } else {
            format!("; the directory ruled out {}", excluded.join(", "))
        };
        format!(
            " Note: the username is unconfirmed: Slack substituted a user mention \
             (`<@{user_id}>`) for the first part of the name, but the workspace directory \
             could not confirm which username it was. This bind resolved to {name}, the \
             sole remaining suffix match for -{suffix}{ruled_out}; its candidate username \
             {token} is unconfirmed. If that is the wrong agent, send !end in this thread \
             to end this binding, then start a new bind for the intended agent (for example \
             by asking the coordinator in plain words to open its thread). Renaming the \
             agent so its name does not start with a workspace username avoids the detour."
        )
    }
}

/// The notice posted when a mention bind lands in a thread that is already
/// bound (#2953). A thread's bind target changes only after `!end` ends
/// its binding, so a reconstruction naming a different agent is explained
/// and not applied, and its message is not delivered; a reconstruction
/// naming the bound agent itself confirms the unchanged binding and its
/// message is delivered as usual. The refusal diverges deliberately
/// from a plain `!@other <msg>` in a bound thread (one delivery to the
/// typed name, no binding change, no notice): the plain name is typed
/// in full, while the reconstruction's target is inferred, so an
/// inferred bind to a different agent is refused with this notice
/// rather than routing the message to a guessed agent.
pub(crate) fn mention_already_bound_notice(
    name: &str,
    token: &str,
    suffix: &str,
    verified: bool,
    excluded: &[String],
    user_id: &str,
    bound_name: &str,
) -> String {
    let note = mention_bind_ack_note(name, token, suffix, verified, excluded, user_id);
    if name == bound_name {
        format!(
            "This thread is already bound to {bound_name}; the binding is unchanged and \
             messages here still go to it.{note}"
        )
    } else {
        format!(
            "This thread is already bound to {bound_name}, so this bind did not change \
             it: a thread's bind target changes only after !end ends its binding.{note} \
             The reconstructed bind to {name} was not applied, and this message was not \
             delivered to {name} or to {bound_name}. Send !end in this thread, then send \
             the bind again to bind {name}."
        )
    }
}

/// The reply for a mention bind that could not be reconstructed: it names
/// the reconstructed name (or pattern), the candidates, what the directory
/// did and did not decide, and the rename workaround, and states that
/// nothing was bound or delivered. The mentioned user ID is rendered in a
/// code span so the reply does not itself mention (and ping) that user.
pub(crate) fn render_mention_collision(
    mention: &MentionBind,
    candidates: &[&str],
    reason: &MentionCollision,
) -> String {
    let mut out = match &mention.label {
        Some(token) => format!(
            "Slack rendered @{token} as a user mention of `<@{}>`, so the bridge received \
             the bind as one token with the mention substituted for the first part of the \
             name, not as the full agent name.",
            mention.user_id
        ),
        None => format!(
            "Slack rendered the first part of the name as a user mention of a workspace \
             user (`<@{}>`), so the bridge received the bind as one token with the mention \
             substituted for the first part of the name, not as the full agent name.",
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
        match mention.reconstructed_name() {
            // The labelled form counts as its exact reconstruction
            // only, so name that reconstruction as the unmatched one
            // rather than framing the refusal around the suffix.
            Some(name) => out.push_str(&format!(
                " Candidates matching the reconstructed name {name}: none."
            )),
            None => out.push_str(" Candidates matching that suffix: none."),
        }
    } else {
        out.push_str(&format!(
            " Candidates matching that suffix: {}.",
            candidates.join(", ")
        ));
    }
    match reason {
        MentionCollision::NoCandidate => match mention.reconstructed_name() {
            Some(name) if !agent_queue::registry::is_agent_name(&name) => out.push_str(
                " That reconstructed name is not a valid agent name, so it is not a \
                 registered agent.",
            ),
            Some(_) => out.push_str(" That reconstructed name is not a registered agent."),
            None => out.push_str(" No registered agent matches the reconstructed pattern."),
        },
        MentionCollision::DirectoryMismatch => out.push_str(
            " The workspace directory answered for every candidate and ruled them all \
             out: none of the candidates' mention-usernames is the mentioned user, so no \
             candidate username reconstructs the name.",
        ),
        MentionCollision::Ambiguous(names) => out.push_str(&format!(
            " More than one candidate is verified as reconstructing the name ({}), so \
             the bind is ambiguous.",
            names.join(", ")
        )),
        MentionCollision::Undecided {
            unresolved,
            verified,
            excluded,
        } => {
            out.push_str(&format!(
                " The workspace directory did not answer for {}, so the bridge cannot \
                 decide whether {} reconstructs the name.",
                unresolved.join(", "),
                unresolved.join(", ")
            ));
            if !verified.is_empty() {
                out.push_str(&format!(
                    " {} is verified, but an unresolved candidate might match too.",
                    verified.join(", ")
                ));
            } else if unresolved.len() > 1 {
                out.push_str(
                    " More than one candidate remains, so the bind is ambiguous without \
                     directory answers.",
                );
            }
            if !excluded.is_empty() {
                out.push_str(&format!(
                    " The directory ruled out {}.",
                    excluded.join(", ")
                ));
            }
            out.push_str(" Send the bind again to retry once the directory answers.");
        }
    }
    out.push_str(
        " Rename the agent so its name does not start with a workspace username, then \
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
    pub model_override: Option<String>,
    pub profile: Option<String>,
    /// The record's `role` mark, when it carries one (a liaison seat
    /// under the ordering policy, #2950).
    pub record_role: Option<String>,
    pub cwd: Option<String>,
    pub pane_id: Option<String>,
    pub created_at: Option<f64>,
    /// The well-formed `managed_by` edge: (agent, token, registry).
    pub managed_by: Option<(String, String, String)>,
    /// Whether a `managed_by` value is recorded but does not count
    /// as an edge, a proof-less one included (#3127).
    pub managed_by_malformed: bool,
    pub created_by: Option<String>,
    pub former_tokens: Vec<String>,
    pub pinned: bool,
    pub pinned_source: String,
    pub pinned_explicit: Option<bool>,
    /// This agent's display parent ([`display_parents`]), which the
    /// snapshot's pinned classification reads.
    pub parent: Option<String>,
    /// What the agent is for (#1342 agent-purpose-line), detail view only.
    pub purpose: Option<String>,
    /// The role-effective tree's note for this lane (`managed`,
    /// `unclassified`, `parked`, and the rest), from the same
    /// derivation that placed it.
    pub control: String,
    /// A departure marker names this agent's current token exactly.
    pub departing: bool,
    /// Whether the lane spends a direct-report span, which display
    /// placement alone can't say: a free lane hung under the
    /// coordinator counts for nobody.
    pub counting: bool,
    /// The recorded resolved manager, when the effective edge
    /// rolled up from one.
    pub recorded_parent: Option<String>,
    /// The finished stamp, carried from the registry view that
    /// placed the lane. Without it the chart showed a span rolled
    /// up past a finished manager and never said the manager had
    /// finished, which is the one fact that explains the shape.
    pub finished: Option<crate::subagents::Finished>,
}

/// The registry as one `!who` answer sees it.
#[derive(Clone, Debug)]
pub(crate) struct BangSnapshot {
    /// The designated coordinator's current name, resolved from the
    /// designation by token as `agentctl tree` resolves it.
    pub coordinator: Option<String>,
    /// Validated designation name/token, even when no record answers.
    pub designation: Option<(String, String)>,
    /// Canonical registry path managed-by edges must name.
    pub registry: std::path::PathBuf,
    pub host: String,
    pub agents: Vec<BangAgent>,
    /// The owner ordering facts (#2950 agentctl-tab-ordering-policy)
    /// `!who` orders roots and children by, so the chat tree agrees
    /// with `tree()` sibling order. Their parents are the
    /// role-effective ones, root fallback included, and
    /// [`display_parents`] only fills in what a reader that
    /// claimed no parents left out (#3127).
    pub facts: crate::tab_order::OrderFacts,
    /// Why the departure markers couldn't be trusted, when they
    /// couldn't. The reader claimed no recorded parents then, so
    /// the chart has to say so rather than let its fallback
    /// placement pass for a derivation.
    pub departure_error: Option<String>,
}

/// The one parent map a `!who` chart places, scopes, counts, and
/// details agents by (#3127 chat-who-effective-tree).
///
/// The snapshot's parents already carry the role-effective
/// derivation, root fallback and cycle cut included, so for an
/// ordinary registry this map only checks them: a registered
/// designated coordinator has no parent, and every other agent
/// keeps the one the tree gave it. What the filling-in is still
/// for is a reader that claimed no parents at all. Malformed
/// departure markers make the registry view refuse its whole
/// tree, and the chart then hangs everyone under the coordinator
/// beside a footnote saying that placement is the display
/// fallback alone, rather than showing a flat list that reads
/// like a derivation. A cycle header can likewise only come from
/// a map nobody derived, since the tree cuts an authorized cycle
/// at its first member and a nominal one finds nobody.
/// With no registered coordinator the map is the given parents
/// themselves, which keeps the missing-designation and
/// no-designation charts as they were.
///
/// Only edges between registered agents count, and a self-edge is
/// no usable parent, as the control tree already judges it.
pub(crate) fn display_parents(
    coordinator: Option<&str>,
    names: &[String],
    resolved: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let known: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let mut parents: BTreeMap<String, String> = resolved
        .iter()
        .filter(|(child, parent)| {
            child.as_str() != parent.as_str()
                && known.contains(child.as_str())
                && known.contains(parent.as_str())
        })
        .map(|(child, parent)| (child.clone(), parent.clone()))
        .collect();
    let Some(root) = coordinator.filter(|root| known.contains(root)) else {
        return parents;
    };
    parents.remove(root);
    for name in names {
        if name != root && !parents.contains_key(name) {
            parents.insert(name.clone(), root.to_owned());
        }
    }
    parents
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
            // A model override is pending until relaunch (#2841 review);
            // the chart names the model actually recorded for this run.
            let model = record
                .model
                .clone()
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
                model_override: record.model_override,
                profile,
                record_role: record.record_role,
                cwd: Some(record.cwd),
                pane_id: record.pane_id.filter(|pane| !pane.is_empty()),
                created_at: Some(record.created_at),
                managed_by: record
                    .managed_by
                    .map(|edge| (edge.agent, edge.token, edge.registry)),
                managed_by_malformed: record.managed_by_malformed,
                created_by: record.created_by,
                former_tokens: record.former_tokens,
                pinned: false,
                pinned_source: "none".to_owned(),
                pinned_explicit: record.pinned_explicit,
                parent: None,
                purpose: record.purpose.filter(|purpose| !purpose.is_empty()),
                control: record.control,
                departing: record.departing,
                counting: record.counting,
                recorded_parent: record.recorded_parent,
                finished: record.finished,
            }
        })
        .collect();
    let coordinator = view.designated;
    // Display placement (#3127), so the pinned classification
    // follows the tree the chart shows.
    let names: Vec<String> = agents.iter().map(|agent| agent.name.clone()).collect();
    let shown = display_parents(coordinator.as_deref(), &names, &parents);
    for agent in &mut agents {
        agent.parent = shown.get(&agent.name).cloned();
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
    // role-effective parents above, and thread-pinned workers from
    // this registry's bridges.
    let roles = crate::tab_order::profile_roles(registry);
    // Discovery whole, as tab order reads it: a journal-bearing
    // bridge ranks nobody here either, and its unchecked row rides
    // in the facts instead of vanishing with the candidates.
    let discovery = crate::chat_lookup::discovery_for_registry(registry);
    let unchecked_bridges = crate::tab_order::unchecked_journal_bridges(&discovery.evidence);
    let candidates = discovery.candidates;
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
        unchecked_bridges,
    };
    BangSnapshot {
        coordinator,
        designation: view.designation,
        registry: view.registry,
        host,
        agents,
        facts,
        departure_error: view.departure_error,
    }
}

/// Render unscoped `!who` with no live probe.
#[cfg(test)]
pub(crate) fn render_who(snapshot: &BangSnapshot) -> String {
    super::who::render_who(snapshot, None, None)
}

/// Render unscoped `!who NAME` with no live probe.
#[cfg(test)]
pub(crate) fn render_who_one(snapshot: &BangSnapshot, name: &str) -> String {
    super::who::render_who_one(snapshot, name, None, None)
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

    /// `extra` with a current manager grant under `root`. An
    /// assigned edge alone creates no authority any more, so a
    /// scene that means a real manager has to grant the role, or
    /// its reports roll straight past it.
    fn granted(mut extra: Value, registry: &str, root: &str, root_token: &str) -> Value {
        extra["manager_role"] = serde_json::json!({
            "schema": "agentctl-manager-role/v1", "state": "granted",
            "grant_id": "0123456789abcdef0123456789abcdef",
            "root": {"name": root, "registry": registry, "token": root_token},
            "changed_at": 1.0,
            "proof": {"kind": "designated-coordinator", "agent": root,
                "token": root_token},
            "charter_attempt": 1,
        });
        extra
    }

    fn shown_names(who: &str) -> Vec<&str> {
        who.lines()
            .filter_map(|line| line.trim().strip_prefix("- "))
            .filter(|rest| rest.contains(" — "))
            .map(|rest| rest.split_whitespace().next().unwrap())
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
        // Parsing is loose about the label: a reconstruction that cannot
        // be an agent name still parses, so the decision refuses it by
        // name instead of falling through to generic help.
        let invalid_label =
            parse_mention_bind("!<@U0ORBIT001|Orbit>-example-lane hi").expect("loose label");
        assert_eq!(
            invalid_label.reconstructed_name().as_deref(),
            Some("Orbit-example-lane")
        );
        assert_eq!(parse_mention_bind("!<@U0ORBIT001|>-example-lane hi"), None);
        assert_eq!(parse_mention_bind("!<@>-example-lane hi"), None);
    }

    #[test]
    fn mention_candidates_match_the_full_username_prefix() {
        let names = [
            "other-example-lane",
            "orbit-example-lane",
            "orbit-other",
            "a-b-example-lane",
            "example-lane",
            "orbit-example-lane",
            "-example-lane",
        ];
        // Every name ending in `-suffix` is a candidate, verified by its
        // full prefix as the username: `a-b-example-lane` hypothesises
        // the hyphenated username `a-b`, not just its first token.
        assert_eq!(
            mention_candidates(&names, "example-lane"),
            [
                "a-b-example-lane",
                "orbit-example-lane",
                "other-example-lane"
            ]
        );
        assert_eq!(
            mention_candidates(&["a-lane", "b-lane"], "lane"),
            ["a-lane", "b-lane"]
        );
        assert!(mention_candidates(&names, "").is_empty());
        assert!(mention_candidates(&names, "missing").is_empty());
        assert_eq!(
            mention_username("a-b-example-lane", "example-lane"),
            Some("a-b")
        );
        assert_eq!(mention_username("example-lane", "example-lane"), None);

        let labelled = parse_mention_bind("!<@U0ORBIT001|orbit>-example-lane hi").unwrap();
        assert_eq!(
            mention_bind_candidates(&names, &labelled),
            ["orbit-example-lane"],
            "the labelled form counts as its exact candidate only"
        );
        let bare = parse_mention_bind("!<@U0ORBIT001>-example-lane hi").unwrap();
        assert_eq!(
            mention_bind_candidates(&names, &bare),
            [
                "a-b-example-lane",
                "orbit-example-lane",
                "other-example-lane"
            ]
        );
        assert_eq!(mention_token(&bare, "a-b-example-lane"), "a-b");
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
        let outcomes = |pairs: &[(&str, CandidateOutcome)]| {
            MentionVerification::from_outcomes(
                pairs
                    .iter()
                    .map(|(name, outcome)| ((*name).to_owned(), *outcome))
                    .collect(),
            )
        };

        // The directory verifies `orbit` as the mention-username and
        // rules `other` out, so orbit + -example-lane binds verified.
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                outcomes(&[
                    ("orbit-example-lane", CandidateOutcome::Verified),
                    ("other-example-lane", CandidateOutcome::Excluded),
                ]),
            ),
            MentionDecision::Bind {
                name: "orbit-example-lane".to_owned(),
                verified: true,
                excluded: vec!["other-example-lane".to_owned()],
            }
        );
        // Complete verification ruling every candidate out is the only
        // directory mismatch.
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                outcomes(&[
                    ("orbit-example-lane", CandidateOutcome::Excluded),
                    ("other-example-lane", CandidateOutcome::Excluded),
                ]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::DirectoryMismatch
            }
        );
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                outcomes(&[
                    ("orbit-example-lane", CandidateOutcome::Verified),
                    ("other-example-lane", CandidateOutcome::Verified),
                ]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::Ambiguous(vec![
                    "orbit-example-lane".to_owned(),
                    "other-example-lane".to_owned(),
                ])
            }
        );
        // Partial verification is undecided, never a mismatch and never a
        // verified bind: one verified plus one unresolved, one candidate
        // never answered at all, and no answers at all.
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                outcomes(&[
                    ("orbit-example-lane", CandidateOutcome::Verified),
                    ("other-example-lane", CandidateOutcome::Unresolved),
                ]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::Undecided {
                    unresolved: vec!["other-example-lane".to_owned()],
                    verified: vec!["orbit-example-lane".to_owned()],
                    excluded: Vec::new(),
                }
            }
        );
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                outcomes(&[("orbit-example-lane", CandidateOutcome::Verified)]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::Undecided {
                    unresolved: vec!["other-example-lane".to_owned()],
                    verified: vec!["orbit-example-lane".to_owned()],
                    excluded: Vec::new(),
                }
            },
            "a candidate verification never answered counts unresolved"
        );
        assert_eq!(
            decide_mention_bind(&both, &bare, MentionVerification::unavailable(&both)),
            MentionDecision::Collision {
                reason: MentionCollision::Undecided {
                    unresolved: vec![
                        "orbit-example-lane".to_owned(),
                        "other-example-lane".to_owned(),
                    ],
                    verified: Vec::new(),
                    excluded: Vec::new(),
                }
            }
        );
        // Excluded candidates are removed: a sole remaining unresolved
        // candidate binds unverified, as does a single candidate with no
        // directory at all.
        assert_eq!(
            decide_mention_bind(
                &both,
                &bare,
                outcomes(&[
                    ("orbit-example-lane", CandidateOutcome::Excluded),
                    ("other-example-lane", CandidateOutcome::Unresolved),
                ]),
            ),
            MentionDecision::Bind {
                name: "other-example-lane".to_owned(),
                verified: false,
                excluded: vec!["orbit-example-lane".to_owned()],
            }
        );
        assert_eq!(
            decide_mention_bind(
                &["orbit-example-lane"],
                &bare,
                MentionVerification::unavailable(&["orbit-example-lane"])
            ),
            MentionDecision::Bind {
                name: "orbit-example-lane".to_owned(),
                verified: false,
                excluded: Vec::new(),
            }
        );
        assert_eq!(
            decide_mention_bind(&[], &bare, MentionVerification::default()),
            MentionDecision::Collision {
                reason: MentionCollision::NoCandidate
            }
        );

        // Label exactness: other candidates neither bind nor make it
        // ambiguous, and excluding the exact candidate is a mismatch
        // even when another candidate verifies.
        let labelled = parse_mention_bind("!<@U0ORBIT001|orbit>-example-lane hi").unwrap();
        assert_eq!(
            decide_mention_bind(&both, &labelled, MentionVerification::unavailable(&both)),
            MentionDecision::Bind {
                name: "orbit-example-lane".to_owned(),
                verified: false,
                excluded: Vec::new(),
            }
        );
        assert_eq!(
            decide_mention_bind(
                &both,
                &labelled,
                outcomes(&[
                    ("orbit-example-lane", CandidateOutcome::Excluded),
                    ("other-example-lane", CandidateOutcome::Verified),
                ]),
            ),
            MentionDecision::Collision {
                reason: MentionCollision::DirectoryMismatch
            }
        );
        assert_eq!(
            decide_mention_bind(
                &["other-example-lane"],
                &labelled,
                MentionVerification::unavailable(&["other-example-lane"])
            ),
            MentionDecision::Collision {
                reason: MentionCollision::NoCandidate
            }
        );

        // An invalid labelled reconstruction is refused by name.
        let invalid = parse_mention_bind("!<@U0ORBIT001|Orbit>-example-lane hi").unwrap();
        assert_eq!(
            decide_mention_bind(&both, &invalid, MentionVerification::unavailable(&both)),
            MentionDecision::Collision {
                reason: MentionCollision::NoCandidate
            }
        );
        let invalid_refusal =
            render_mention_collision(&invalid, &[], &MentionCollision::NoCandidate);
        assert!(
            invalid_refusal.contains("Reconstructed name: Orbit-example-lane"),
            "{invalid_refusal}"
        );
        assert!(
            invalid_refusal.contains("not a valid agent name"),
            "{invalid_refusal}"
        );

        let verified_note = mention_bind_ack_note(
            "orbit-example-lane",
            "orbit",
            "example-lane",
            true,
            &["other-example-lane".to_owned()],
            "U0ORBIT001",
        );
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
        // The unverified note claims no rendered username: it says the
        // username is unconfirmed, names the sole remaining suffix match
        // and the ruled-out candidates, and gives the `!end` recovery.
        let unverified_note = mention_bind_ack_note(
            "other-example-lane",
            "other",
            "example-lane",
            false,
            &["orbit-example-lane".to_owned()],
            "U0ORBIT001",
        );
        assert!(
            unverified_note.contains("the username is unconfirmed"),
            "{unverified_note}"
        );
        assert!(
            unverified_note.contains("sole remaining suffix match for -example-lane"),
            "{unverified_note}"
        );
        assert!(
            unverified_note.contains("the directory ruled out orbit-example-lane"),
            "{unverified_note}"
        );
        assert!(unverified_note.contains("send !end"), "{unverified_note}");
        assert!(
            !unverified_note.contains("Slack rendered @other"),
            "{unverified_note}"
        );
        assert!(
            unverified_note.contains("`<@U0ORBIT001>`"),
            "{unverified_note}"
        );

        // Already-bound notices: a different agent is explained and not
        // applied; the bound agent itself is confirmed unchanged.
        let different = mention_already_bound_notice(
            "other-example-lane",
            "other",
            "example-lane",
            true,
            &[],
            "U0OTHER001",
            "orbit-example-lane",
        );
        assert!(
            different.contains("already bound to orbit-example-lane"),
            "{different}"
        );
        assert!(different.contains("was not applied"), "{different}");
        assert!(different.contains("Send !end"), "{different}");
        let same = mention_already_bound_notice(
            "orbit-example-lane",
            "orbit",
            "example-lane",
            true,
            &[],
            "U0ORBIT001",
            "orbit-example-lane",
        );
        assert!(same.contains("binding is unchanged"), "{same}");
        assert!(
            same.contains("already bound to orbit-example-lane"),
            "{same}"
        );

        // An unknown reconstructed agent is refused by name.
        let unknown = parse_mention_bind("!<@U0ORBIT001|orbit>-nope-lane hi").unwrap();
        let refusal = render_mention_collision(&unknown, &[], &MentionCollision::NoCandidate);
        assert!(
            refusal.contains("Reconstructed name: orbit-nope-lane"),
            "{refusal}"
        );
        assert!(
            refusal.contains("Candidates matching the reconstructed name orbit-nope-lane: none"),
            "{refusal}"
        );
        assert!(
            !refusal.contains("Candidates matching that suffix: none"),
            "{refusal}"
        );
        assert!(refusal.contains("not a registered agent"), "{refusal}");
        assert!(
            refusal.contains("Nothing was bound or delivered"),
            "{refusal}"
        );
        assert!(
            refusal
                .contains("Rename the agent so its name does not start with a workspace username"),
            "{refusal}"
        );

        // Collision replies render the user ID in a code span (no live
        // mention), and word complete and partial verification truthfully.
        let mismatch = render_mention_collision(&bare, &both, &MentionCollision::DirectoryMismatch);
        assert!(mismatch.contains("`<@U0ORBIT001>`"), "{mismatch}");
        assert!(!mismatch.contains("mention of <@"), "{mismatch}");
        assert!(
            mismatch.contains("answered for every candidate and ruled them all out"),
            "{mismatch}"
        );
        let undecided = render_mention_collision(
            &bare,
            &both,
            &MentionCollision::Undecided {
                unresolved: vec!["other-example-lane".to_owned()],
                verified: vec!["orbit-example-lane".to_owned()],
                excluded: Vec::new(),
            },
        );
        assert!(
            undecided.contains("did not answer for other-example-lane"),
            "{undecided}"
        );
        assert!(
            undecided.contains("Send the bind again to retry"),
            "{undecided}"
        );
        assert!(!undecided.contains("ruled them all out"), "{undecided}");
        assert!(
            undecided.contains("Nothing was bound or delivered"),
            "{undecided}"
        );

        // The collision post's operation ID is namespaced away from the
        // ordinary bang answer for the same message.
        assert_ne!(
            bang_operation_id("spaces/example", "spaces/example/messages/1"),
            mention_collision_operation_id("spaces/example", "spaces/example/messages/1")
        );
        assert_eq!(
            mention_collision_operation_id("spaces/example", "spaces/example/messages/1"),
            mention_collision_operation_id("spaces/example", "spaces/example/messages/1")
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
            model_override: None,
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: parent.map(|p| (p.to_owned(), format!("t-{p}"), String::new())),
            managed_by_malformed: false,
            created_by: None,
            former_tokens: Vec::new(),
            pinned,
            pinned_source: "test".to_owned(),
            pinned_explicit: None,
            parent: parent.map(str::to_owned),
            purpose: (name == "worker").then(|| "fix the parser".to_owned()),
            control: if parent.is_some() {
                "managed"
            } else {
                "unmanaged"
            }
            .to_owned(),
            departing: false,
            counting: parent.is_some(),
            recorded_parent: parent.map(str::to_owned),
            finished: None,
        };
        let snapshot = BangSnapshot {
            coordinator: Some("coordb".to_owned()),
            designation: None,
            registry: std::path::PathBuf::new(),
            host: "host-a".to_owned(),
            agents: vec![
                agent("coordb", None, true),
                agent("lieutenant", Some("coordb"), true),
                agent("worker", Some("lieutenant"), false),
            ],
            departure_error: None,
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
        assert!(!who.contains("**Pinned"), "{who}");
        assert!(!who.contains("**Ephemeral:**"), "{who}");
        assert!(
            who.contains("- coordb (2 reports) — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("  - lieutenant (1 report) — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("    - worker — claude/opus — unverified"),
            "{who}"
        );
        assert!(!who.contains("managed by lieutenant"), "{who}");
        let one = render_who_one(&snapshot, "worker");
        assert!(
            one.contains("**worker** — claude/opus — unverified"),
            "{one}"
        );
        assert!(one.contains("- managed by: lieutenant"), "{one}");
        // #1342: purpose is a detail-view line only; the tree stays terse.
        assert!(one.contains("- purpose: fix the parser"), "{one}");
        assert!(!who.contains("fix the parser"), "{who}");
        assert!(HELP_TEXT.contains("**Owner commands**"));
        assert!(HELP_TEXT.contains("- `!who`"));
        assert!(HELP_TEXT.contains("`· departing`"));
        assert!(HELP_TEXT.contains("`· finished (KIND)`"));
        assert!(HELP_TEXT.contains("`- finished: KIND`"));
        assert!(!HELP_TEXT.contains("keeps its own header"));
        // #3171: the list is where a person finds the token, so it has to
        // carry the boundary as well as the promise.
        assert!(HELP_TEXT.contains("- `!nobots` anywhere in a message"));
        assert!(HELP_TEXT.contains("no request, no reaction and no reply"));
        assert!(HELP_TEXT.contains("`!nobots.` counts and `!nobotsx` doesn't"));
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
        // The two sub-coordinators hold real grants, since a
        // nominal manager ranks as the worker it is and its leaves
        // would roll up to the lead instead of nesting here.
        let write_manager = |name: &str, token: &str| {
            write_record(
                &registry,
                name,
                token,
                granted(
                    serde_json::json!({"model": "opus", "managed_by": {
                        "agent": "mm-lead", "registry": registry_text,
                        "token": "t-lead", "proof": "assigned",
                    }}),
                    &registry_text,
                    "mm-lead",
                    "t-lead",
                ),
            );
        };
        write_agent("mm-lead", "t-lead", None);
        write_agent("zz-liaison", "t-liaison", Some(("mm-lead", "t-lead")));
        write_manager("mm-sub-big", "t-sub-big");
        write_agent("zz-leaf1", "t-leaf1", Some(("mm-sub-big", "t-sub-big")));
        write_agent("zz-leaf2", "t-leaf2", Some(("mm-sub-big", "t-sub-big")));
        write_manager("aa-sub-small", "t-sub-small");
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
            replaced_by: None,
            replaced_notice_body: None,
            opened_by: None,
            pending_notice: None,
            ended_at_millis: None,
            superseded_by_thread_id: None,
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
        // edge proves no parent, so neither inflates `sub`'s report
        // count or ranks it above its one true report. The
        // role-effective parents still hang the proof-less lane
        // under the coordinator (#3127), which is why the lead's
        // nesting count holds it while its span doesn't.
        let registry = private_registry("who-corrupt");
        let registry_text = registry_text(&registry);
        let edge = |parent: &str, token: &str| {
            serde_json::json!({"managed_by": {
                "agent": parent, "registry": registry_text,
                "token": token, "proof": "assigned",
            }})
        };
        write_record(&registry, "lead", "t-lead", serde_json::json!({}));
        write_record(
            &registry,
            "sub",
            "t-sub",
            granted(edge("lead", "t-lead"), &registry_text, "lead", "t-lead"),
        );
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
                ("proofless-leaf".to_owned(), "lead".to_owned()),
                ("sub".to_owned(), "lead".to_owned()),
            ])
        );
        let counts = snap.facts.counts();
        assert_eq!(counts["sub"].direct, 1, "only the true report counts");
        assert_eq!(counts["sub"].transitive, 1);
        assert_eq!(counts["lead"].transitive, 3);
        let who = render_who(&snap);
        assert_eq!(
            shown_names(&who),
            ["lead", "sub", "leaf", "proofless-leaf"],
            "{who}"
        );
        assert!(who.contains("- lead (3 reports)"), "{who}");
        assert!(who.contains("\n  - proofless-leaf"), "{who}");
        let one = render_who_one(&snap, "proofless-leaf");
        assert!(
            one.contains(
                "- managed by: (none usable — the recorded managed_by edge is \
                 malformed or missing its proof, so it does not count; shown \
                 under lead, the designated coordinator)"
            ),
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
    fn who_cycles_render_nested_with_back_edge_leaves() {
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
            model_override: None,
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: Some((parent.to_owned(), format!("t-{parent}"), String::new())),
            managed_by_malformed: false,
            created_by: None,
            former_tokens: Vec::new(),
            pinned: true,
            pinned_source: "explicit".to_owned(),
            pinned_explicit: Some(true),
            parent: Some(parent.to_owned()),
            purpose: None,
            control: "managed".to_owned(),
            departing: false,
            counting: true,
            recorded_parent: Some(parent.to_owned()),
            finished: None,
        };
        let snapshot = BangSnapshot {
            coordinator: None,
            designation: None,
            registry: std::path::PathBuf::new(),
            host: "host-a".to_owned(),
            agents: vec![
                agent("aa-small", "bb-mid"),
                agent("bb-mid", "aa-small"),
                agent("mm-mid", "zz-big"),
                agent("yy-leaf1", "zz-big"),
                agent("yy-leaf2", "zz-big"),
                agent("zz-big", "mm-mid"),
            ],
            departure_error: None,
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
        // #2841: disconnected cycles keep shared-key component order,
        // with a header and one back-edge leaf instead of a flat list.
        assert!(
            who.contains("- (managed_by cycle)\n  - mm-mid — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("    - zz-big — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("      - mm-mid (cycle: already shown above)\n      - yy-leaf1 — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("- (managed_by cycle)\n  - aa-small — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("    - bb-mid — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(!who.contains("managed by zz-big"), "{who}");
    }

    #[test]
    fn who_snapshot_cycle_is_cut_by_the_derivation() {
        // Through `snapshot()` on real records: a cycle between
        // two granted managers never reaches the renderer as a
        // cycle. The derivation cuts it at the first member in
        // record order and hangs that member under the coordinator,
        // exactly as `tree()` presents it, so the header and
        // back-edge leaf above belong only to a map nobody derived.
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
        for (name, token, parent, parent_token) in [
            ("aa-cycle", "t-aa", "bb-cycle", "t-bb"),
            ("bb-cycle", "t-bb", "aa-cycle", "t-aa"),
        ] {
            write_record(
                &registry,
                name,
                token,
                granted(
                    serde_json::json!({"model": "opus", "managed_by": {
                        "agent": parent, "registry": registry_text,
                        "token": parent_token, "proof": "assigned",
                    }}),
                    &registry_text,
                    "lead",
                    "t-lead",
                ),
            );
        }
        write_agent("mm-leaf", "t-mm", Some(("bb-cycle", "t-bb")));
        write_designation(&registry, "lead", "t-lead");

        let snap = snapshot(&registry);
        assert_eq!(
            snap.facts.parents,
            BTreeMap::from([
                ("aa-cycle".to_owned(), "lead".to_owned()),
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
        assert!(!who.contains("managed_by cycle"), "{who}");
        assert!(
            who.contains("  - aa-cycle (2 reports) — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("    - bb-cycle (1 report) — claude/opus — unverified · pinned"),
            "{who}"
        );
        assert!(
            who.contains("      - mm-leaf — claude/opus — unverified"),
            "{who}"
        );
        // The cut member's detail still says why it sits there.
        let one = render_who_one(&snap, "aa-cycle");
        assert!(one.contains("- managed by: lead\n"), "{one}");
        assert!(
            one.contains("- control: cycle (recorded manager: bb-cycle); counting: yes"),
            "{one}"
        );
        assert!(!who.contains("**Ephemeral:**"), "{who}");
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_one_shows_the_resolved_parent_or_manager_not_here() {
        // #2950 round 3: `!who NAME` shows the parent the edge
        // resolves to, never the edge's raw name — a pre-rename edge
        // names the parent's current name. An edge into a foreign
        // registry and an edge to a token nobody answers to are
        // different causes, so the detail no longer folds them into
        // one "outside or stopped" line (#3127).
        let registry = private_registry("who-one-resolved");
        let registry_text = registry_text(&registry);
        write_record(&registry, "lead", "t-lead", serde_json::json!({}));
        write_record(
            &registry,
            "new-parent",
            "t-new-parent",
            granted(
                serde_json::json!({"former_tokens": ["t-old-parent"]}),
                &registry_text,
                "lead",
                "t-lead",
            ),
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
        let foreign = render_who_one(&snap, "foreign-child");
        assert!(
            foreign.contains(
                "- managed by: (none usable — the recorded managed_by names lead \
                 in another registry; shown under lead, the designated coordinator)"
            ),
            "{foreign}"
        );
        assert!(!foreign.contains("/elsewhere-registry"), "{foreign}");
        let unmatched = render_who_one(&snap, "unmatched-child");
        assert!(
            unmatched.contains(
                "- managed by: (none usable — the recorded managed_by names lead \
                 in this registry, but no record answers to its token; the lead \
                 registered here is a different generation; shown under lead, \
                 the designated coordinator)"
            ),
            "{unmatched}"
        );
        assert!(!unmatched.contains("t-gone"), "{unmatched}");
        for one in [&foreign, &unmatched] {
            assert!(!one.contains("outside this registry or stopped"), "{one}");
            assert!(!one.contains("- managed by: lead\n"), "{one}");
        }
        // Both lanes and the renamed parent's tree sit under lead,
        // so the channel count and the report count agree.
        let who = render_who(&snap);
        assert!(who.contains("— 5 agent(s)"), "{who}");
        assert!(who.contains("- lead (4 reports)"), "{who}");
        assert_eq!(shown_names(&who).len(), 5, "{who}");
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_effective_tree_hangs_unusable_edges_under_the_coordinator() {
        // #3127, through `snapshot()` on real records, in the live
        // shape that flattened the channel: lanes name the
        // coordinator by an earlier generation's token, beside every
        // other way an edge can fail to resolve, a granted
        // three-level tree, a stopped-but-registered manager, and a
        // cycle between two granted managers. The derivation hangs
        // the fallbacks under the coordinator, rolls a stopped
        // manager's report up to it, and cuts the cycle, so the
        // chart holds everyone once and counts only what it shows.
        let registry = private_registry("who-effective");
        let registry_text = registry_text(&registry);
        let edge = |parent: &str, token: &str| {
            serde_json::json!({"model": "opus", "managed_by": {
                "agent": parent, "registry": registry_text,
                "token": token, "proof": "harness-ancestry",
            }})
        };
        write_record(
            &registry,
            "coord",
            "t-coord",
            serde_json::json!({"model": "opus"}),
        );
        for name in ["stale-one", "stale-two"] {
            write_record(
                &registry,
                name,
                &format!("t-{name}"),
                edge("coord", "t-coord-earlier"),
            );
        }
        write_record(
            &registry,
            "stale-child",
            "t-stale-child",
            edge("stale-one", "t-stale-one"),
        );
        write_record(
            &registry,
            "loner",
            "t-loner",
            serde_json::json!({"model": "opus"}),
        );
        write_record(
            &registry,
            "proofless",
            "t-proofless",
            serde_json::json!({"model": "opus", "managed_by": {
                "agent": "coord", "registry": registry_text, "token": "t-coord",
            }}),
        );
        write_record(
            &registry,
            "foreign",
            "t-foreign",
            serde_json::json!({"model": "opus", "managed_by": {
                "agent": "elsewhere-boss", "registry": "/elsewhere-registry",
                "token": "t-elsewhere", "proof": "assigned",
            }}),
        );
        write_record(
            &registry,
            "missing-child",
            "t-missing-child",
            edge("gone-boss", "t-gone-boss"),
        );
        write_record(
            &registry,
            "self-lane",
            "t-self-lane",
            edge("self-lane", "t-self-lane"),
        );
        let mut stopped = edge("coord", "t-coord");
        stopped["lifecycle"] = serde_json::json!("stopped");
        write_record(&registry, "stopped-boss", "t-stopped-boss", stopped);
        write_record(
            &registry,
            "stopped-child",
            "t-stopped-child",
            edge("stopped-boss", "t-stopped-boss"),
        );
        write_record(
            &registry,
            "lead",
            "t-lead",
            granted(edge("coord", "t-coord"), &registry_text, "coord", "t-coord"),
        );
        write_record(&registry, "leaf", "t-leaf", edge("lead", "t-lead"));
        write_record(
            &registry,
            "aa-cycle",
            "t-aa-cycle",
            granted(
                edge("bb-cycle", "t-bb-cycle"),
                &registry_text,
                "coord",
                "t-coord",
            ),
        );
        write_record(
            &registry,
            "bb-cycle",
            "t-bb-cycle",
            granted(
                edge("aa-cycle", "t-aa-cycle"),
                &registry_text,
                "coord",
                "t-coord",
            ),
        );
        write_record(
            &registry,
            "cycle-leaf",
            "t-cycle-leaf",
            edge("bb-cycle", "t-bb-cycle"),
        );
        write_designation(&registry, "coord", "t-coord");
        let stale_record = std::fs::read(registry.join("agents/stale-one/agent.json")).unwrap();
        let snap = snapshot(&registry);
        // The ordering facts carry the same role-effective parents
        // the chart places by (#2950), so the coordinator's nesting
        // count is everyone else and a nominal manager ranks as a
        // worker. Counting a span is a different question, and the
        // detail lines below are where a reader sees it.
        for name in [
            "stale-one",
            "stale-two",
            "loner",
            "proofless",
            "foreign",
            "missing-child",
            "self-lane",
        ] {
            assert_eq!(
                snap.facts.parents.get(name).map(String::as_str),
                Some("coord"),
                "{name}"
            );
        }
        assert_eq!(snap.facts.parents.len(), 15);
        assert_eq!(snap.facts.counts()["coord"].transitive, 15);
        let parent = |name: &str| {
            snap.agents
                .iter()
                .find(|agent| agent.name == name)
                .unwrap()
                .parent
                .as_deref()
        };
        assert_eq!(parent("stale-one"), Some("coord"));
        assert_eq!(parent("aa-cycle"), Some("coord"));

        let who = render_who(&snap);
        assert!(who.contains("Sub-agents of coord"), "{who}");
        assert!(who.contains("— 16 agent(s)"), "{who}");
        let shown = shown_names(&who);
        assert_eq!(shown.len(), 16, "{who}");
        assert_eq!(
            shown.iter().collect::<BTreeSet<_>>().len(),
            16,
            "each agent exactly once: {who}"
        );
        // Everyone under the coordinator, in the shape the
        // derivation gave them: a stale lane and a stopped manager
        // hold nothing, so their recorded reports sit beside them
        // rather than under them, and the cycle nests from its cut
        // member with no header of its own.
        assert!(who.contains("- coord (15 reports)"), "{who}");
        for line in [
            "\n  - stale-one —",
            "\n  - stale-child —",
            "\n  - stale-two —",
            "\n  - loner —",
            "\n  - proofless —",
            "\n  - foreign —",
            "\n  - missing-child —",
            "\n  - self-lane —",
            "\n  - stopped-boss — claude/opus — stopped",
            "\n  - stopped-child —",
            "\n  - lead (1 report)",
            "\n    - leaf",
            "\n  - aa-cycle (2 reports) —",
            "\n    - bb-cycle (1 report) —",
            "\n      - cycle-leaf —",
        ] {
            assert!(who.contains(line), "{line:?} in {who}");
        }
        assert!(!who.contains("managed_by cycle"), "{who}");
        assert!(!who.contains("outside this registry or stopped"), "{who}");
        // `· pinned` needs no legend line above the chart.
        assert!(!who.contains("Legend:"), "{who}");

        let bound = |name: &str| {
            crate::chat_runtime::who::render_who(
                &snap,
                Some(&crate::chat_runtime::who::WhoScope::Bound {
                    name: name.to_owned(),
                    token: format!("t-{name}"),
                }),
                None,
            )
        };
        // This is the loss #3127 names: the coordinator's own thread
        // used to hold one agent. The cut cycle is inside it now,
        // because the derivation gave it a place in this tree.
        let team = bound("coord");
        assert!(team.contains("Sub-team of coord"), "{team}");
        assert!(team.contains("— 16 agent(s)"), "{team}");
        assert!(team.contains("- coord (15 reports)"), "{team}");
        assert!(team.contains("· this thread"), "{team}");
        assert_eq!(shown_names(&team).len(), 16, "{team}");
        assert!(!team.contains("managed_by cycle"), "{team}");
        // A granted manager's thread keeps its own reports, with
        // neither the coordinator above it nor a sibling leaking
        // in (#3197 chat-who-subtree), and a stale lane's thread
        // holds it alone, since it manages nobody.
        let under = bound("lead");
        assert!(under.contains("— 2 agent(s)"), "{under}");
        assert!(!under.contains("coord"), "{under}");
        assert!(under.contains("- lead (1 report)"), "{under}");
        assert!(under.contains("\n  - leaf"), "{under}");
        assert!(under.contains("\n\nDetails: !who NAME"), "{under}");
        for sibling in ["stale-one", "loner", "stale-two", "aa-cycle"] {
            assert!(!under.contains(sibling), "{sibling} in {under}");
        }
        let alone = bound("stale-one");
        assert!(alone.contains("— 1 agent(s)"), "{alone}");
        assert!(!alone.contains("stale-child"), "{alone}");
        // One detail cause per fallback, each saying where the
        // chart shows the lane. No token or foreign path prints.
        for (name, line) in [
            (
                "stale-one",
                "the coord registered here is a different generation; shown under \
                 coord, the designated coordinator",
            ),
            (
                "loner",
                "- managed by: (none recorded; shown under coord, the designated \
                 coordinator)",
            ),
            (
                "proofless",
                "malformed or missing its proof, so it does not count; shown under coord",
            ),
            (
                "foreign",
                "names elsewhere-boss in another registry; shown under coord",
            ),
            (
                "missing-child",
                "names gone-boss in this registry, but no registered record answers \
                 to its token; shown under coord",
            ),
            ("self-lane", "names this agent itself; shown under coord"),
            (
                "stopped-child",
                "- control: unclassified (recorded manager: stopped-boss); counting: yes",
            ),
            (
                "aa-cycle",
                "- control: cycle (recorded manager: bb-cycle); counting: yes",
            ),
            ("cycle-leaf", "- managed by: bb-cycle\n"),
            (
                "coord",
                "- managed by: (none recorded — the designated coordinator roots \
                 the chart)",
            ),
        ] {
            let one = render_who_one(&snap, name);
            assert!(one.contains(line), "{name}: {one}");
            assert!(!one.contains("t-coord-earlier"), "{name}: {one}");
            assert!(!one.contains("/elsewhere-registry"), "{name}: {one}");
        }
        let coord = render_who_one(&snap, "coord");
        assert!(coord.contains("**coord** (15 reports)"), "{coord}");
        assert_eq!(
            coord
                .lines()
                .filter(|line| {
                    line.trim().starts_with("- ") && line.contains(" — claude/opus —")
                })
                .count(),
            16,
            "{coord}"
        );
        let cycle = render_who_one(&snap, "aa-cycle");
        assert!(cycle.contains("**aa-cycle** (2 reports)"), "{cycle}");
        assert!(cycle.contains("- managed by: coord\n"), "{cycle}");
        // A lane beside the lead's span, looked up from the lead's
        // thread, is outside that team.
        let outside = crate::chat_runtime::who::render_who_one(
            &snap,
            "aa-cycle",
            Some(&crate::chat_runtime::who::WhoScope::Bound {
                name: "lead".to_owned(),
                token: "t-lead".to_owned(),
            }),
            None,
        );
        assert!(
            outside.starts_with("outside this thread's team\n"),
            "{outside}"
        );
        // `!who` reads only: the stale edge is still on disk exactly
        // as it was, because display placement isn't a repair.
        assert_eq!(
            std::fs::read(registry.join("agents/stale-one/agent.json")).unwrap(),
            stale_record
        );
        std::fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn who_designated_coordinator_with_a_parent_renders_everyone_once() {
        // #3127: the designated coordinator's own edge resolves to
        // a liaison. Effective-root semantics win everywhere, as in
        // `agentctl tree`: the coordinator roots the chart, the
        // liaison hangs under it, and the old designated-first walk
        // that printed the coordinator's subtree twice is gone. The
        // ordering facts carry the same tree, so the liaison ranks
        // as the leaf the chart shows rather than leading the
        // children on reports only its raw edge claimed (#2950).
        let registry = private_registry("who-designated-parent");
        let registry_text = registry_text(&registry);
        let edge = |parent: &str, token: &str| {
            serde_json::json!({"model": "opus", "managed_by": {
                "agent": parent, "registry": registry_text,
                "token": token, "proof": "assigned",
            }})
        };
        write_record(
            &registry,
            "liaison",
            "t-liaison",
            serde_json::json!({"model": "opus"}),
        );
        write_record(&registry, "coord", "t-coord", edge("liaison", "t-liaison"));
        write_record(&registry, "lane", "t-lane", edge("coord", "t-coord"));
        write_record(
            &registry,
            "lead",
            "t-lead",
            granted(edge("coord", "t-coord"), &registry_text, "coord", "t-coord"),
        );
        write_record(&registry, "leaf", "t-leaf", edge("lead", "t-lead"));
        write_designation(&registry, "coord", "t-coord");

        let snap = snapshot(&registry);
        assert_eq!(
            snap.facts.parents.get("coord"),
            None,
            "the root has no parent, whatever its edge says"
        );
        assert_eq!(
            snap.agents
                .iter()
                .find(|agent| agent.name == "coord")
                .unwrap()
                .recorded_parent
                .as_deref(),
            Some("liaison"),
            "the recorded edge survives as an annotation"
        );
        assert_eq!(snap.facts.counts()["liaison"].transitive, 0);
        assert_eq!(snap.facts.counts()["coord"].transitive, 4);
        let who = render_who(&snap);
        assert!(who.contains("— 5 agent(s)"), "{who}");
        assert_eq!(
            shown_names(&who),
            ["coord", "lead", "leaf", "lane", "liaison"],
            "{who}"
        );
        assert!(who.contains("- coord (4 reports)"), "{who}");
        assert!(who.contains("\n  - liaison —"), "{who}");
        assert!(!who.contains("liaison ("), "{who}");

        let bound = |name: &str| {
            crate::chat_runtime::who::render_who(
                &snap,
                Some(&crate::chat_runtime::who::WhoScope::Bound {
                    name: name.to_owned(),
                    token: format!("t-{name}"),
                }),
                None,
            )
        };
        let team = bound("coord");
        assert!(team.contains("— 5 agent(s)"), "{team}");
        assert_eq!(shown_names(&team).len(), 5, "{team}");
        let under = bound("liaison");
        assert!(under.contains("— 1 agent(s)"), "{under}");
        assert!(!under.contains("coord"), "{under}");
        assert!(under.contains("- liaison —"), "{under}");
        assert!(under.contains("· this thread"), "{under}");
        for sibling in ["lead", "leaf", "lane"] {
            assert!(!under.contains(sibling), "{sibling} in {under}");
        }
        // The lead's chart stops at the lead; nobody above it
        // prints, the coordinator included.
        let lead = bound("lead");
        assert!(lead.contains("— 2 agent(s)"), "{lead}");
        assert!(!lead.contains("coord"), "{lead}");
        assert!(!lead.contains("liaison"), "{lead}");

        let coord = render_who_one(&snap, "coord");
        assert!(coord.contains("**coord** (4 reports)"), "{coord}");
        assert!(
            coord.contains(
                "- managed by: (none — the designated coordinator roots the chart; \
                 its recorded managed_by resolves to liaison)"
            ),
            "{coord}"
        );
        assert_eq!(
            coord
                .lines()
                .filter(|line| {
                    line.trim().starts_with("- ") && line.contains(" — claude/opus —")
                })
                .count(),
            5,
            "{coord}"
        );
        let liaison = render_who_one(&snap, "liaison");
        assert!(
            liaison.contains(
                "- managed by: (none recorded; shown under coord, the designated \
                 coordinator)"
            ),
            "{liaison}"
        );
        assert!(!liaison.contains("reports)"), "{liaison}");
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
                model_override: None,
                profile: None,
                record_role: None,
                cwd: None,
                pane_id: None,
                created_at: None,
                managed_by: None,
                managed_by_malformed: false,
                created_by: None,
                former_tokens: Vec::new(),
                pinned: true,
                pinned_source: "explicit".to_owned(),
                pinned_explicit: Some(true),
                parent: None,
                purpose: None,
                control: "unmanaged".to_owned(),
                departing: false,
                counting: false,
                recorded_parent: None,
                finished: None,
            })
            .collect();
        let snapshot = BangSnapshot {
            coordinator: None,
            designation: None,
            registry: std::path::PathBuf::new(),
            host: "host-a".to_owned(),
            agents,
            departure_error: None,
            facts: crate::tab_order::OrderFacts::default(),
        };
        let who = render_who(&snapshot);
        let shown = shown_names(&who);
        assert_eq!(shown.len(), 43, "{who}");
        assert!(who.lines().count() <= 50, "{who}");
        assert_eq!(shown.first().copied(), Some("worker-00"), "{who}");
        assert_eq!(shown.last().copied(), Some("worker-42"), "{who}");
        assert!(who.contains("- +12 more agents at top level"), "{who}");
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
            model_override: None,
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: parent.map(|p| (p.to_owned(), format!("t-{p}"), String::new())),
            managed_by_malformed: false,
            created_by: None,
            former_tokens: Vec::new(),
            pinned: true,
            pinned_source: "explicit".to_owned(),
            pinned_explicit: Some(true),
            parent: parent.map(str::to_owned),
            purpose: None,
            control: if parent.is_some() {
                "managed"
            } else {
                "unmanaged"
            }
            .to_owned(),
            departing: false,
            counting: parent.is_some(),
            recorded_parent: parent.map(str::to_owned),
            finished: None,
        };
        let snapshot = BangSnapshot {
            coordinator: None,
            designation: None,
            registry: std::path::PathBuf::new(),
            host: "host-a".to_owned(),
            agents: vec![
                agent("mm-worker-root", None),
                agent("aa-pinned-root", None),
                agent("aa-leaf", Some("zz-coord-root")),
                agent("zz-coord-root", None),
            ],
            departure_error: None,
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
            .map(|rest| rest.split_whitespace().next().unwrap())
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
