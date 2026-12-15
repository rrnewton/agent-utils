//! Checked authorship for one bridge post (#3060
//! chat-authorship-events).
//!
//! Authorship is proof, not routing. A context is built only from
//! the proof in hand where the words were written or the command
//! was gathered: current config, a current binding, a body header,
//! an environment name, and a request target never fill it. There
//! is deliberately no `Default` and no builder that fills bridge,
//! so every production caller says its path, and a test fixture
//! that proves nothing says [`PostContext::unknown`] in words.

use serde::Deserialize as _;
use serde_json::{json, Value};

/// Who proved to have written one post.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorKind {
    /// A named registered agent.
    Agent,
    /// Agentctl itself.
    Bridge,
    /// A proved owner terminal.
    Operator,
    /// The trace driver, for one named agent.
    Trace,
    /// No proof stands.
    Unknown,
}

impl AuthorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Bridge => "bridge",
            Self::Operator => "operator",
            Self::Trace => "trace",
            Self::Unknown => "unknown",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "agent" => Self::Agent,
            "bridge" => Self::Bridge,
            "operator" => Self::Operator,
            "trace" => Self::Trace,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
}

/// The closed path family one post came through. A new path adds a
/// row to the #3060 table first, or it posts unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorOrigin {
    /// A screen, transcript, headless-log, or late captured block.
    CapturedReply,
    /// A missed block posted from the transcript.
    CaptureMissReply,
    /// `chat reply`, by caller proof.
    CommandReply,
    /// A typed stored uncertain, goal, goal-failure, or retire notice.
    StoredBridgeNotice,
    /// A bang help, who, refusal, collision, or no-row end answer.
    BangAnswer,
    /// A binding ack, end, replaced, rename, sweep, unbind, or rebind notice.
    BindingNotice,
    /// A relay dispatch receipt.
    RelayReceipt,
    /// A headless approval request, refusal, or decision.
    ApprovalNotice,
    /// A held-work warning, repeat, or resolved repost.
    OwnerAlarm,
    /// An admission capacity hold or recovery.
    CapacityNotice,
    /// A provider gap reconcile notice.
    GapNotice,
    /// A capture-miss, never-printed, screen-table, or runaway warning.
    ReplyWarning,
    /// The bridge target moved.
    RepointNotice,
    /// A stale draft notice, draft included.
    StaleComposer,
    /// The #3059 bridge-down watcher alarm, through publish.
    WatcherAlarm,
    /// An open-thread root, by caller proof, never the target.
    OpenThreadRoot,
    /// `chat publish`, by caller proof.
    CliPublish,
    /// A daily or replacement trace root.
    TraceRoot,
    /// A trace entry, sent references or an omission line included.
    TraceEntry,
    /// A stand-alone trace omission post only.
    TraceOmission,
    /// An older, lost, or unproved durable fact.
    Unknown,
}

impl AuthorOrigin {
    fn as_str(self) -> &'static str {
        match self {
            Self::CapturedReply => "captured_reply",
            Self::CaptureMissReply => "capture_miss_reply",
            Self::CommandReply => "command_reply",
            Self::StoredBridgeNotice => "stored_bridge_notice",
            Self::BangAnswer => "bang_answer",
            Self::BindingNotice => "binding_notice",
            Self::RelayReceipt => "relay_receipt",
            Self::ApprovalNotice => "approval_notice",
            Self::OwnerAlarm => "owner_alarm",
            Self::CapacityNotice => "capacity_notice",
            Self::GapNotice => "gap_notice",
            Self::ReplyWarning => "reply_warning",
            Self::RepointNotice => "repoint_notice",
            Self::StaleComposer => "stale_composer",
            Self::WatcherAlarm => "watcher_alarm",
            Self::OpenThreadRoot => "open_thread_root",
            Self::CliPublish => "cli_publish",
            Self::TraceRoot => "trace_root",
            Self::TraceEntry => "trace_entry",
            Self::TraceOmission => "trace_omission",
            Self::Unknown => "unknown",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "captured_reply" => Self::CapturedReply,
            "capture_miss_reply" => Self::CaptureMissReply,
            "command_reply" => Self::CommandReply,
            "stored_bridge_notice" => Self::StoredBridgeNotice,
            "bang_answer" => Self::BangAnswer,
            "binding_notice" => Self::BindingNotice,
            "relay_receipt" => Self::RelayReceipt,
            "approval_notice" => Self::ApprovalNotice,
            "owner_alarm" => Self::OwnerAlarm,
            "capacity_notice" => Self::CapacityNotice,
            "gap_notice" => Self::GapNotice,
            "reply_warning" => Self::ReplyWarning,
            "repoint_notice" => Self::RepointNotice,
            "stale_composer" => Self::StaleComposer,
            "watcher_alarm" => Self::WatcherAlarm,
            "open_thread_root" => Self::OpenThreadRoot,
            "cli_publish" => Self::CliPublish,
            "trace_root" => Self::TraceRoot,
            "trace_entry" => Self::TraceEntry,
            "trace_omission" => Self::TraceOmission,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }

    fn admits(self, kind: AuthorKind) -> bool {
        use AuthorKind as K;
        match self {
            Self::CapturedReply | Self::CaptureMissReply => kind == K::Agent,
            Self::CommandReply | Self::OpenThreadRoot | Self::CliPublish => {
                matches!(kind, K::Agent | K::Operator | K::Unknown)
            }
            Self::StoredBridgeNotice
            | Self::BangAnswer
            | Self::BindingNotice
            | Self::RelayReceipt
            | Self::ApprovalNotice
            | Self::OwnerAlarm
            | Self::CapacityNotice
            | Self::GapNotice
            | Self::ReplyWarning
            | Self::RepointNotice
            | Self::StaleComposer
            | Self::WatcherAlarm => kind == K::Bridge,
            Self::TraceRoot | Self::TraceEntry | Self::TraceOmission => kind == K::Trace,
            Self::Unknown => kind == K::Unknown,
        }
    }
}

fn valid_agent(name: &str) -> bool {
    // The one widest shared agent-name validator
    // (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`). The chat registry and
    // bridge config admit only a narrower subset, so no proved,
    // captured, or trace name this build can hold loses its stamp
    // here, and a durable block a wider build wrote still decodes.
    crate::foreign::registry::require_valid_name(name).is_ok()
}

fn valid_hex(value: &str, digits: usize) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == digits
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Whether `value` is a binding id in the #3056 form.
#[must_use]
pub(crate) fn valid_binding_id(value: &str) -> bool {
    valid_hex(value, 64)
}

fn valid_message_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 2048 && !value.chars().any(char::is_control)
}

/// The whole proved context of one post: author, and only where
/// the call site proved them, a binding id, a reply ordinal, and
/// the message answered. No request key, raw token, path, actor
/// word, or free-form reason can stand here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostContext {
    kind: AuthorKind,
    origin: AuthorOrigin,
    agent: Option<String>,
    generation: Option<String>,
    binding_id: Option<String>,
    reply_ordinal: Option<u32>,
    replied_to_message_id: Option<String>,
}

impl PostContext {
    fn bare(kind: AuthorKind, origin: AuthorOrigin) -> Self {
        Self {
            kind,
            origin,
            agent: None,
            generation: None,
            binding_id: None,
            reply_ordinal: None,
            replied_to_message_id: None,
        }
    }

    fn checked(
        kind: AuthorKind,
        origin: AuthorOrigin,
        agent: Option<String>,
        generation: Option<String>,
    ) -> Self {
        if !origin.admits(kind) {
            return Self::unknown();
        }
        let named = matches!(kind, AuthorKind::Agent | AuthorKind::Trace);
        if named != agent.as_deref().is_some_and(valid_agent) || (!named && agent.is_some()) {
            return Self::unknown();
        }
        // A bad marker alone drops only the marker. A generation
        // rides only on an agent, never on trace or bridge words.
        let generation = generation
            .filter(|_| kind == AuthorKind::Agent)
            .filter(|marker| valid_hex(marker, 12));
        Self {
            generation,
            agent,
            ..Self::bare(kind, origin)
        }
    }

    /// No proof stands.
    #[must_use]
    pub fn unknown() -> Self {
        Self::bare(AuthorKind::Unknown, AuthorOrigin::Unknown)
    }

    /// An unproved caller on a path whose family is proved.
    #[must_use]
    pub fn unproved(origin: AuthorOrigin) -> Self {
        Self::checked(AuthorKind::Unknown, origin, None, None)
    }

    /// Agentctl itself wrote this notice.
    #[must_use]
    pub fn bridge(origin: AuthorOrigin) -> Self {
        Self::checked(AuthorKind::Bridge, origin, None, None)
    }

    /// A proved owner terminal.
    #[must_use]
    pub fn operator(origin: AuthorOrigin) -> Self {
        Self::checked(AuthorKind::Operator, origin, None, None)
    }

    /// A named agent. `generation` is the existing token marker of
    /// the same proof that proved the name, or `None` where no one
    /// snapshot proves it, as in capture.
    #[must_use]
    pub fn agent(origin: AuthorOrigin, name: &str, generation: Option<&str>) -> Self {
        Self::checked(
            AuthorKind::Agent,
            origin,
            Some(name.to_owned()),
            generation.map(str::to_owned),
        )
    }

    /// The trace driver reading one named agent, with no generation.
    #[must_use]
    pub fn trace(origin: AuthorOrigin, name: &str) -> Self {
        Self::checked(AuthorKind::Trace, origin, Some(name.to_owned()), None)
    }

    /// Attach the #3056 id of the exact row a binding notice was
    /// built from. Any other origin, or a bad form, carries none;
    /// no flush-time lookup guesses one.
    #[must_use]
    pub fn with_binding_id(mut self, binding_id: Option<String>) -> Self {
        if self.origin == AuthorOrigin::BindingNotice {
            self.binding_id = binding_id.filter(|id| valid_binding_id(id));
        }
        self
    }

    /// Attach a stored reply's record ordinal and the request
    /// message it answers, both durable facts at send time.
    #[must_use]
    pub(crate) fn with_stored_reply(mut self, ordinal: u32, replied_to: &str) -> Self {
        if matches!(
            self.origin,
            AuthorOrigin::CapturedReply
                | AuthorOrigin::CaptureMissReply
                | AuthorOrigin::CommandReply
                | AuthorOrigin::StoredBridgeNotice
                | AuthorOrigin::Unknown
        ) {
            self.reply_ordinal = (1..=999_999).contains(&ordinal).then_some(ordinal);
            self.replied_to_message_id =
                valid_message_id(replied_to).then(|| replied_to.to_owned());
        }
        self
    }

    /// Attach the message a relay receipt answers.
    #[must_use]
    pub(crate) fn with_replied_to(mut self, replied_to: &str) -> Self {
        if self.origin == AuthorOrigin::RelayReceipt {
            self.replied_to_message_id =
                valid_message_id(replied_to).then(|| replied_to.to_owned());
        }
        self
    }

    /// The author kind.
    #[must_use]
    pub fn kind(&self) -> AuthorKind {
        self.kind
    }

    /// The closed origin.
    #[must_use]
    pub fn origin(&self) -> AuthorOrigin {
        self.origin
    }

    /// The exact binding row id, where proved.
    #[must_use]
    pub fn binding_id(&self) -> Option<&str> {
        self.binding_id.as_deref()
    }

    /// The stored reply ordinal, where proved.
    #[must_use]
    pub fn reply_ordinal(&self) -> Option<u32> {
        self.reply_ordinal
    }

    /// The message answered, where proved.
    #[must_use]
    pub fn replied_to_message_id(&self) -> Option<&str> {
        self.replied_to_message_id.as_deref()
    }

    /// The additive v1 author object, all four keys always.
    #[must_use]
    pub fn author_value(&self) -> Value {
        json!({
            "kind": self.kind.as_str(),
            "origin": self.origin.as_str(),
            "agent": self.agent,
            "generation": self.generation,
        })
    }

    /// This author as a durable block. Facts beside the author
    /// stay out: a reply derives its ordinal and request at send,
    /// and a bang post holds its binding id in its own key.
    #[must_use]
    pub(crate) fn durable_author(&self) -> Option<Value> {
        Some(self.author_value())
    }

    /// Read one parsed durable author block. A malformed,
    /// oversized, unknown-code, or wrong-typed block is unknown,
    /// and a malformed generation marker alone drops only the
    /// marker, keeping the agent stamp. This lenience starts only
    /// after the record file's own bounds and strict JSON parse:
    /// a block pushing the file past its bound, duplicate
    /// top-level `author` fields, or deep nesting can still make
    /// the record unreadable. Unknown keys inside a small block
    /// are ignored, so an additive key keeps its stamp.
    #[must_use]
    pub(crate) fn from_author_value(value: &Value) -> Self {
        if value.to_string().len() > 1024 {
            return Self::unknown();
        }
        let Some(object) = value.as_object() else {
            return Self::unknown();
        };
        let word = |key: &str| object.get(key).and_then(Value::as_str);
        let (Some(kind), Some(origin)) = (
            word("kind").and_then(AuthorKind::parse),
            word("origin").and_then(AuthorOrigin::parse),
        ) else {
            return Self::unknown();
        };
        let optional = |key: &str| match object.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        };
        let (Some(agent), Some(generation)) = (optional("agent"), optional("generation")) else {
            return Self::unknown();
        };
        if generation.is_some() && kind != AuthorKind::Agent {
            return Self::unknown();
        }
        Self::checked(kind, origin, agent, generation)
    }
}

/// Serde for a durable author block: keep only its canonical
/// checked form, or nothing. Normalising at decode is what keeps
/// an oversized or future block from failing a record's byte
/// reservation or a notice's bounds on the way back in.
pub(crate) fn lenient_author<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match PostContext::from_author_value(&value) {
        context if context == PostContext::unknown() && value != context.author_value() => None,
        context => Some(context.author_value()),
    })
}

/// Serde for a durable binding id: a wrong-typed or bad-form value
/// reads absent once the record has parsed.
pub(crate) fn lenient_binding_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .filter(|id| valid_binding_id(id))
        .map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_table_and_bounds_fail_to_unknown_or_absent() {
        assert_eq!(
            PostContext::bridge(AuthorOrigin::CapturedReply),
            PostContext::unknown()
        );
        assert_eq!(
            PostContext::agent(AuthorOrigin::CapturedReply, "Bad Name", None),
            PostContext::unknown()
        );
        assert_eq!(
            PostContext::agent(AuthorOrigin::CapturedReply, "lane-a", Some("raw-token"))
                .author_value(),
            json!({"kind":"agent","origin":"captured_reply","agent":"lane-a","generation":null})
        );
        let relay = PostContext::bridge(AuthorOrigin::RelayReceipt)
            .with_binding_id(Some(format!("sha256:{}", "a".repeat(64))))
            .with_replied_to("C1/messages/1");
        assert_eq!(relay.binding_id(), None);
        assert_eq!(relay.replied_to_message_id(), Some("C1/messages/1"));
        assert_eq!(
            PostContext::unknown().with_stored_reply(1_000_000, "x\ny"),
            PostContext::unknown()
        );
    }

    #[test]
    fn every_shared_grammar_name_keeps_its_stamp() {
        // Boundary names of the shared grammar through capture,
        // command, trace, and durable decode, not only a bad name.
        let longest = format!("Z{}", "a_9-".repeat(15) + "abc");
        assert_eq!(longest.len(), 64);
        for name in ["Lane_A", "9lane", "a", longest.as_str()] {
            for origin in [AuthorOrigin::CapturedReply, AuthorOrigin::CommandReply] {
                let context = PostContext::agent(origin, name, None);
                assert_eq!(context.author_value()["agent"], name, "{name} {origin:?}");
                assert_eq!(
                    PostContext::from_author_value(&context.author_value()),
                    context
                );
            }
            assert_eq!(
                PostContext::trace(AuthorOrigin::TraceEntry, name).author_value()["agent"],
                name
            );
        }
        let too_long = "a".repeat(65);
        for name in ["", "-lane", "_lane", "lane.a", too_long.as_str()] {
            assert_eq!(
                PostContext::agent(AuthorOrigin::CommandReply, name, None),
                PostContext::unknown(),
                "{name:?}"
            );
        }
        // A malformed marker drops only the marker.
        assert_eq!(
            PostContext::from_author_value(&json!({"kind":"agent","origin":"command_reply",
                "agent":"Lane_A","generation":"sha256:XYZ"})),
            PostContext::agent(AuthorOrigin::CommandReply, "Lane_A", None)
        );
    }

    #[test]
    fn durable_blocks_decode_totally() {
        for bad in [
            json!("agent"),
            json!({"kind":"agent","origin":"future_origin","agent":"lane-a","generation":null}),
            json!({"kind":"bridge","origin":"bang_answer","agent":"lane-a","generation":null}),
            json!({"kind":"agent","origin":"command_reply","agent":7,"generation":null}),
            json!({"kind":"trace","origin":"trace_entry","agent":"lane-a","generation":"sha256:0123456789ab"}),
            json!({"kind":"agent","origin":"command_reply","agent":"lane-a","generation":null,"pad":"x".repeat(2000)}),
        ] {
            assert_eq!(PostContext::from_author_value(&bad), PostContext::unknown());
        }
        let additive = json!({"kind":"unknown","origin":"command_reply","agent":null,
            "generation":null,"later":true});
        assert_eq!(
            PostContext::from_author_value(&additive),
            PostContext::unproved(AuthorOrigin::CommandReply)
        );
    }
}
