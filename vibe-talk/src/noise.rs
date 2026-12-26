//! Messages that are read automatically: the owner's noise rules. `#196 auto-read-noise`.
//!
//! A coding agent posts `_Working…_` as a thread reply the moment it starts on something, and the
//! real answer arrives later as a separate message. In the owner's main space nine of the latest
//! fifty messages were exactly that placeholder, and every one of them sat in the to-do list, got
//! an unread row, and was counted in every digest as though it were news. This module is how a
//! message like that is treated as already read without anybody tapping Done on it.
//!
//! # Read state is still OURS
//!
//! "Read" here is this server's own local read state — the same overlay `#50 todo-view` and
//! `#61 unread-status` describe in [`crate::store`]. Nothing here moves the source chat service's
//! own read cursor, and nothing here is written to it. The upstream-read route is a different act
//! and this module never reaches it.
//!
//! # Evaluated, never recorded
//!
//! The obvious implementation — dismiss every matching message as it arrives — is the wrong one,
//! for three reasons that each turn into a bug the owner cannot diagnose:
//!
//! * **An edit would not bring the message back.** Some agents edit the placeholder into the real
//!   answer. A dismissal written when the text said "Working…" would keep the finished answer out
//!   of the list forever.
//! * **Removing a rule would not undo it.** Every message the rule ever caught would stay
//!   dismissed, so a mistaken rule could only be cleaned up message by message.
//! * **It would be a write on a read.** Matching happens while serving a read, and a read-scope
//!   caller never writes anything durable here; see [`crate::http`].
//!
//! So a rule is applied to the message's CURRENT text every time a message is served, and the
//! answer rides on the message as [`crate::model::Message::noise`]. The page, the to-do list, the
//! counts, the digest and the agent's tools all read that one flag, so there is one predicate and
//! it lives here — the page deliberately has no JavaScript copy of the matcher.
//!
//! # Deliberately trivial
//!
//! Not a regular expression. A rule matches a message when the message's WHOLE text, normalised,
//! equals the rule, normalised the same way — see [`normalise`]. A rule ending in `*` matches the
//! START of a message instead. That is the whole language, and it is small on purpose: a rule
//! hides messages from the person it is for, so it has to be possible to predict exactly what one
//! will catch by reading it. A regex whose author got it slightly wrong hides real messages
//! silently, which is the one failure this feature must not have.
//!
//! The chat bridge's own warnings are the one built-in exception
//! (`#3401 bridge-warnings-auto-read`), and they don't weaken that argument: the owner can't edit
//! them, so nobody can get one slightly wrong in Settings. [`BRIDGE_WARNINGS`] explains what the
//! library holds and, more importantly, what it refuses.
//!
//! # A failure shows more, never less
//!
//! When the rules or the exemptions cannot be read, nothing is treated as noise: the reader sees
//! the placeholders exactly as he did before this existed. The opposite fallback would hide
//! messages on the strength of a store that is not answering.

use std::collections::HashSet;
use std::sync::LazyLock;

use crate::model::{ChannelId, Message, MessageId, UserId};
use crate::state::AppState;
use crate::store::StoreError;

/// The rules a deployment starts with, until the owner saves a list of his own.
///
/// One rule, from the evidence the owner pointed at: the placeholder a coding agent posts while it
/// works. Written with the real ellipsis because that is what the agent sends; [`normalise`]
/// makes `Working...` match it too.
pub const DEFAULT_RULES: &[&str] = &["Working…"];

/// The most rules the server will keep.
///
/// Every served message is compared against every rule, and the list is shown whole in Settings.
/// Fifty is far more than a person curates by hand and still a fixed ceiling on both costs.
pub const MAX_RULES: usize = 50;

/// The longest rule, in characters.
///
/// A rule is a short placeholder phrase. A paragraph-long rule would be a way of hiding one
/// specific real message, which is what Done is for.
pub const MAX_RULE_CHARS: usize = 200;

/// The one-line statement of how a rule matches, shown where the owner edits the list.
///
/// The server's sentence, quoted by the page rather than restated there — the same rule
/// `ALIAS_NOTICE` and `INBOX_NOTICE` follow — so the description cannot drift from the matcher it
/// describes, which is the code just below it.
pub const MATCHING_RULE: &str = "A message counts as read when its whole text is one of these, \
                                 or when it's one of the chat bridge's own warnings. \
                                 Case, spacing, surrounding _ * ~ emphasis, and \"...\" versus \
                                 \"…\" are ignored; end a rule with * to match how a message \
                                 starts. The bridge warnings are built in, judged by author \
                                 and shape together, and \"Not noise\" brings either kind \
                                 back. This is vibe-talk's own read state; the chat service \
                                 is not told.";

/// The markdown emphasis characters stripped from both ends before comparing.
const EMPHASIS: [char; 3] = ['_', '*', '~'];

/// The text a rule and a message are compared as.
///
/// In order: surrounding whitespace and emphasis markers off (`_Working…_` and `**Working…**`
/// are the same placeholder), every run of whitespace collapsed to one space, lowercased, and the
/// one-character ellipsis spelled as three dots so `Working…` and `Working...` agree.
///
/// Emphasis is stripped from the ENDS only, alternating with whitespace until neither is left —
/// `_ Working… _` is the placeholder too. A marker in the middle of the text is part of the text.
#[must_use]
pub fn normalise(text: &str) -> String {
    let stripped = text.trim_matches(|c: char| c.is_whitespace() || EMPHASIS.contains(&c));
    stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace('…', "...")
}

/// One rule, ready to compare.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    /// The normalised text.
    key: String,
    /// Whether the rule matches the start of a message rather than the whole of it.
    prefix: bool,
}

impl Rule {
    /// Read one rule as the owner wrote it, or `None` when nothing is left to compare.
    ///
    /// A trailing `*` makes it a prefix rule — UNLESS the rule also starts with `*`, in which case
    /// the pair is emphasis and is stripped like any other. Without that exception, pasting
    /// `**Done**` from a chat app would quietly become "anything starting with done", which
    /// catches real messages; with it, a prefix rule is always one somebody meant.
    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (body, prefix) = match trimmed.strip_suffix('*') {
            Some(rest) if !trimmed.starts_with('*') => (rest, true),
            _ => (trimmed, false),
        };
        let key = normalise(body);
        (!key.is_empty()).then_some(Self { key, prefix })
    }

    fn matches(&self, normalised: &str) -> bool {
        if self.prefix {
            normalised.starts_with(&self.key)
        } else {
            normalised == self.key
        }
    }
}

/// A list of rules, compiled once per read.
#[derive(Clone, Debug, Default)]
pub struct Matcher {
    rules: Vec<Rule>,
}

impl Matcher {
    /// Compile the rules. One that has nothing left once normalised is skipped rather than
    /// matched: the store refuses those at the door, so meeting one here means a row written by
    /// some other version, and the safe reading of it is "matches nothing".
    #[must_use]
    pub fn new<S: AsRef<str>>(rules: &[S]) -> Self {
        Self {
            rules: rules
                .iter()
                .filter_map(|rule| Rule::parse(rule.as_ref()))
                .collect(),
        }
    }

    /// Whether `content` is noise under these rules.
    ///
    /// An empty message — an attachment with no text, say — is never noise: no rule can be empty,
    /// so there is nothing for it to equal, and "no text" is not the same as "a placeholder".
    #[must_use]
    pub fn matches(&self, content: &str) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let text = normalise(content);
        !text.is_empty() && self.rules.iter().any(|rule| rule.matches(&text))
    }
}

/// The chat bridge's own warnings, as whole messages. `#3401 bridge-warnings-auto-read`.
///
/// The owner asked for a library of regular expressions for these, because they're useful
/// information that the autoplay reader should never read aloud. Each pattern is one family the
/// bridge posts to a chat at WARNING, taken from the producer that writes it, and the list is
/// deliberately not the bare `[agentctl chat bridge] WARNING:` prefix. A prefix would be shorter
/// and wrong in a way nobody would notice until a real message went missing:
///
/// * **A real reply can carry a warning line.** The bridge posts a reply it missed when printed
///   under a `WARNING: missed when printed…` line, and a reply it could read only from the screen
///   under `WARNING: table read from the screen…`. On the wire those keep the agent's label in
///   front (`[coordinator] [agentctl chat bridge] WARNING: …`), so an anchored pattern can't reach
///   them — and neither family is in this list at all, so an unlabeled copy, a late-tagged copy and
///   a part of one all stay unread too. The pre-#2817 whole-line lead (`[chat-bridge warning: …]`)
///   is left out for the same reason: those two families are the only ones that ever wore it.
/// * **A transport can put a warning in front of real text.** Discord's outbound helper, refused a
///   thread, posts the message in the channel with its thread note as the first line. That note
///   only counts here when it's the whole message, which is how the helper sends it after a relay
///   post.
/// * **NOTICE and ERROR aren't warnings.** An approval request wants an answer, a bang answer is
///   the answer somebody asked for, and a watcher alarm wants a person. Widening past WARNING
///   isn't a judgment this library makes on its own.
///
/// Pane-only warnings are out as well — reply routing errors, the request store's high-water mark,
/// the coordinator's capture-miss notice — because one of those appearing in chat was quoted by
/// somebody, and a quotation is a substantive message.
///
/// Every pattern is anchored at both ends and names its family's characteristic tail where the
/// producer writes one, so substantive text stuck onto a warning stops it matching rather than
/// riding along, apart from the families whose tail is a free-form reason. The italics are
/// optional on each line because the bridge leaves a line plain when an underscore outside a
/// code span would break them. A line break inside a warning may also arrive as a space, and a
/// quoted draft a blank line down, because a converted Slack post joins a paragraph's lines
/// and separates its blocks; Discord stores the text as written, and the tests carry both
/// read-back shapes. The vendor markdown path rebuilds text outside this repository, so it
/// stays unverified here, though the shapes above are the ones its joins can make. What the
/// enumeration costs is stated plainly: a new warning family, or a family whose wording
/// changes, stays unread until its pattern joins the list. That's the direction this module
/// already fails in. A warning too long for one post splits besides, and only its first piece
/// carries the tag, so a split cleared draft's lead and/or quoted chunks may stay unread.
///
/// Shape alone never decides it. [`NoiseFilter`] also requires the bridge's account — the channel
/// provider's `coding_agent_user_ids` when the operator named them, the provider's own bot flag
/// when nobody did — so a person quoting a warning verbatim stays unread, and so does
/// another bot wherever the accounts are named. What vibe-talk holds sets that limit: a message carries its author's id and whether the
/// provider flagged the author as a bot, and nothing carries the bridge's own proved authorship, so
/// where no accounts are named the guard is "a bot, in exactly this shape" rather than "the
/// bridge".
const BRIDGE_WARNINGS: &[(&str, &str)] = &[
    (
        "held messages",
        r#"[0-9]+ of your messages to .+? (?:has|have) not reached it, the oldest sent [0-9]+ min ago \(.+?\)\. Why: (?s:.+)This notice is updated in place in [0-9]+ min unless they are delivered; `agentctl chat alarm ack` silences it until the held messages or the reason change\._?(?:(?:\n| )\[agentctl chat bridge\] NOTICE: Resolved .+?: your messages to .+? are being delivered again\. [0-9]+ messages? (?:was|were) held for [0-9]+ min \(first warning .+?, [0-9]+ warning update\(s\)\)\.)?"#,
    ),
    (
        "misroute quarantine",
        r#"Your message to .+? sent [0-9]+ min ago \(".+"\) was quarantined as a PROBABLE MISROUTE: it may have reached another pane, or no agent at all, and it will not be sent again by itself\. Why: (?s:.+)\. If .+? does not act on it, send it again\._?"#,
    ),
    (
        "uncertain misroute quarantine",
        r#"Your message to .+? sent [0-9]+ min ago \(".+"\) was quarantined as a PROBABLE MISROUTE: whether it reached .+? is unproven, so do not send it again yet\. `agentctl receipt .+` shows the verdict, and resending under that same id rechecks arrival before requeueing\. Why: (?s:.+)\._?"#,
    ),
    (
        "full request store",
        r"New messages to .+? are being held: the bridge's request store is full \([0-9]+ of [0-9]+ requests kept\) and none of them can be retired yet, so [0-9]+ new message\(s\) wait unacknowledged, since .+? \([0-9]+ min, [0-9]+ refusal\(s\)\)\. They are not lost: they are admitted as soon as space frees\. See `agentctl chat health`; `agentctl chat close --request KEY` frees old answered requests\. This warning repeats every [0-9]+ min while the store stays full\._?",
    ),
    (
        "provider gap",
        r"the chat provider lost events in a gap \((?s:.+)\)\. The bridge to .+? kept running; your messages from .+? are being picked up from the channel's history and delivered\.(?: Anything you sent more than [0-9]+ h before the gap cannot be recovered that way; send it again if it still matters\.)?_?",
    ),
    (
        "screen table posted",
        r".+? wrote a reply with a table to your message \(reply ID .+?\), but the bridge could read it only from the screen, where tables can be drawn mangled\. It was posted with a warning line; .+? has been asked to send it again if it reads wrong\._?",
    ),
    (
        "late continuations",
        r".+? wrote [0-9]+ late continuation\(s\) to your message \(reply ID .+?\) before the bridge restarted; they were not posted, because that thread already holds a reply\. They are listed by `agentctl chat late-blocks`\._?",
    ),
    (
        "command-only reply not posted",
        r".+? printed a reply to your message \(reply ID .+?\) [0-9]+ min ago, but command-only replies are forced, so printed blocks are not captured and it was not posted\. .+? has been asked to send it with the chat reply command\._?",
    ),
    (
        "reply not captured",
        r".+? wrote a reply to your message \(reply ID .+?\) [0-9]+ min ago, but the bridge did not capture it, so it was not posted\. .+? has been asked to send it again\._?",
    ),
    (
        "no reply printed",
        r".+? was asked a question \(reply ID .+?\) [0-9]+ min ago and its transcript shows it worked on without printing a reply, so nothing was posted\. .+? has been asked to send it\._?",
    ),
    (
        "identical replies held",
        r".+? sent the same reply repeatedly in one thread, so further copies of that one reply are held back for up to [0-9]+ minutes; different replies still go out\. Ask .+? to look at it if this is not expected\._?",
    ),
    (
        "reply loop",
        r".+?'s replies in one thread look like a loop: more than 60 in 10 minutes\. They keep going, paced at 8 a minute, and nothing is stopped; ask .+? to look at it if this is not expected\._?",
    ),
    (
        "binding ended",
        r"Binding to .+? ended: the agent stopped\. Messages in this thread now go to the coordinator\._?",
    ),
    (
        "uncertain delivery",
        r"The chat bridge could not confirm that this request reached .+?: its delivery has been uncertain for .+?\. It may not have been seen by the agent, and the bridge will not type it again\. Please send the request again if it still needs an answer\._?",
    ),
    (
        "retirement stopped partway",
        r"The chat bridge could not confirm that this request reached .+?: a retirement of it was stopped partway\. It may or may not have reached the agent, and the bridge will not type it again\. Please send the request again if it still needs an answer\._?",
    ),
    (
        "retired, not delivered",
        r"Not delivered: this message was retired by (?s:.+)(?:\n| )_?It was not typed into .+?; send it again if it still needs an answer\._?",
    ),
    (
        "retired, may have been delivered",
        r"May have been delivered: this message was retired by (?s:.+)(?:\n| )_?Its prompt may have reached .+?; check there before sending it again\._?",
    ),
    ("goal not applied", r"Did not apply `.+?` in .+?: (?s:.+)_?"),
    (
        "repoint refused",
        r"repoint to .+? refused, still typing into .+?: (?s:.+) \(asked by .+?\)_?",
    ),
    (
        "approval answer not taken",
        r".+?: (?:an approval answer|`.+?`) was not taken: .+_?",
    ),
    (
        "cleared draft",
        r"The following text was left in the input box and cleared out automatically after not changing for [0-9]+ (?:seconds?|minutes?|hours?):_?(?:\n+>.*)+",
    ),
    (
        "thread note, missing permission",
        r"could not open a thread here \(missing permission\); posted in the channel_?",
    ),
    (
        "thread note, root gone",
        r"could not open a thread here \(the thread root is gone\); posted in the channel_?",
    ),
];

/// The tag every pattern in [`BRIDGE_WARNINGS`] opens with: the current one, or the lead the bridge
/// used before #2817 renamed it, paired with current bodies. Messages actually posted back then
/// mostly wore older wording too, so the old lead catches little history and doesn't claim to.
/// The current body's italics start here, when the line can carry them.
const BRIDGE_WARNING_LEAD: &str =
    r"\A(?:\[agentctl chat bridge\] WARNING: _?|\[chat-bridge WARNING\] )";

/// [`BRIDGE_WARNINGS`], compiled once. A pattern that won't compile is left out rather than
/// stopping the server, because showing a warning beats refusing every read; a test holds the
/// compiled count to the list's, so one can't go missing quietly.
static BRIDGE_WARNING_PATTERNS: LazyLock<Vec<regex::Regex>> = LazyLock::new(|| {
    BRIDGE_WARNINGS
        .iter()
        .filter_map(|(_, pattern)| {
            regex::Regex::new(&format!("{BRIDGE_WARNING_LEAD}(?:{pattern})\\z")).ok()
        })
        .collect()
});

/// Whether `content` is, whole, one of the bridge's own warnings.
///
/// The cheap prefix check comes first, since this runs over every message a read serves and almost
/// none of them are warnings. It only ever rules a message out: the patterns still have to agree,
/// from the start to the end.
fn is_bridge_warning(content: &str) -> bool {
    (content.starts_with("[agentctl chat bridge] WARNING: ")
        || content.starts_with("[chat-bridge WARNING] "))
        && BRIDGE_WARNING_PATTERNS
            .iter()
            .any(|pattern| pattern.is_match(content))
}

/// Check an owner-supplied list of rules, returning it as it will be stored.
///
/// Each rule is trimmed and kept as typed, not normalised: the list is shown back to the owner,
/// and his own spelling is what he will recognise. A rule must be non-empty, at most
/// [`MAX_RULE_CHARS`] characters, free of control characters, and have something left besides
/// markup once normalised — a bare `*` would match every message in every channel. A second rule
/// that normalises to the same thing as an earlier one is dropped, so adding `working...` beside
/// `Working…` changes nothing rather than listing one placeholder twice. An empty list is fine:
/// it is how the owner turns his own rules off. The bridge's warnings
/// aren't his rules, so they stay in force; "Not noise" is how one of those comes back.
///
/// # Errors
///
/// [`StoreError::BadId`] naming what was wrong, or [`StoreError::TooLarge`] for more than
/// [`MAX_RULES`] rules.
pub fn validate_rules<S: AsRef<str>>(raw: &[S]) -> Result<Vec<String>, StoreError> {
    if raw.len() > MAX_RULES {
        return Err(StoreError::TooLarge(format!(
            "at most {MAX_RULES} noise rules are kept"
        )));
    }
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for rule in raw {
        let trimmed = rule.as_ref().trim();
        if trimmed.is_empty() {
            return Err(StoreError::BadId(
                "a noise rule must not be blank".to_owned(),
            ));
        }
        if trimmed.chars().count() > MAX_RULE_CHARS {
            return Err(StoreError::BadId(format!(
                "a noise rule must be at most {MAX_RULE_CHARS} characters"
            )));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(StoreError::BadId(
                "a noise rule must not contain control characters".to_owned(),
            ));
        }
        let Some(parsed) = Rule::parse(trimmed) else {
            return Err(StoreError::BadId(format!(
                "the noise rule {trimmed:?} has no words left once emphasis and `*` are set \
                 aside, so it would match every message"
            )));
        };
        if seen.insert((parsed.key, parsed.prefix)) {
            kept.push(trimmed.to_owned());
        }
    }
    Ok(kept)
}

/// The longest message id an exemption will hold, in bytes.
///
/// The same ceiling the live-ingest route puts on a message id. An exemption names a message the
/// authenticated page was shown, so anything longer is not one.
pub const MAX_EXEMPT_ID_BYTES: usize = 512;

/// Check the ids of a "not noise" request before anything is stored.
///
/// Unlike a dismissal these are not required to be snowflakes: nothing orders them, and the list
/// is only ever consulted by exact id.
///
/// # Errors
///
/// [`StoreError::BadId`] for an empty, oversized or control-character id.
pub fn validate_exempt_ids(ids: &[MessageId]) -> Result<(), StoreError> {
    for id in ids {
        let raw = id.as_str();
        if raw.is_empty() || raw.len() > MAX_EXEMPT_ID_BYTES || raw.chars().any(char::is_control) {
            return Err(StoreError::BadId(format!(
                "{:?} is not a message id this server could have served",
                raw.chars().take(40).collect::<String>()
            )));
        }
    }
    Ok(())
}

/// The rules in force: the owner's saved list, or [`DEFAULT_RULES`] until he has saved one.
///
/// A deployment with no store configured runs on the defaults too — it cannot keep an edit, but
/// the placeholder is still noise there.
///
/// # Errors
///
/// [`StoreError`] when a configured store cannot be read. [`StoreError::Unavailable`] is NOT an
/// error here; see above.
pub async fn current_rules(state: &AppState) -> Result<Vec<String>, StoreError> {
    match state.store.noise_rules().await {
        Ok(Some(saved)) => Ok(saved),
        Ok(None) | Err(StoreError::Unavailable(_)) => Ok(defaults()),
        Err(error) => Err(error),
    }
}

/// [`DEFAULT_RULES`], owned.
#[must_use]
pub fn defaults() -> Vec<String> {
    DEFAULT_RULES
        .iter()
        .map(|rule| (*rule).to_owned())
        .collect()
}

/// Which kind of read-already a message is. The page spends the two alike; everything a model
/// reads doesn't, because a warning is useful information and a placeholder is nothing
/// (`#3401 bridge-warnings-auto-read`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoiseKind {
    /// A placeholder the owner's rules caught.
    Placeholder,
    /// One of the chat bridge's own warnings, by author and shape.
    BridgeWarning,
}

/// The parts of a held copy [`NoiseFilter::kind_parts`] judges from.
pub struct Parts<'a> {
    /// The message's id, for the owner's exemptions.
    pub id: &'a MessageId,
    /// Its author's id.
    pub author_id: &'a UserId,
    /// Whether the provider flagged the author as a bot.
    pub author_is_bot: bool,
    /// The thread it sits in, when it sits in one.
    pub thread_id: Option<&'a str>,
    /// Whether its own copy already carries a transcript class.
    pub transcript: bool,
    /// Whether its own copy already carries a system stamp (`#3453`). The
    /// filter's sets cover a copy that wasn't stamped; this covers a thread
    /// the classifier decided in memory, which no store row names yet.
    pub system: bool,
    /// Whether the copy holds only a snippet of the text. A snippet is never judged whole.
    pub partial: bool,
    /// Its text, as it reads now.
    pub content: &'a str,
}

/// What the owner's rules and the built-in bridge warnings say about one channel's messages,
/// right now.
///
/// Built once per read and applied to every message the read serves. Exempted messages — the
/// owner's "Not noise" on a false positive — are never noise, whatever either kind says, because
/// the rescue has to work on the warnings too or a mistaken pattern could only be fixed by a
/// release.
#[derive(Clone, Debug, Default)]
pub struct NoiseFilter {
    matcher: Matcher,
    exempt: HashSet<String>,
    /// The accounts a bridge warning may come from, or `None` where the library isn't in force
    /// at all ([`NoiseFilter::nothing`]).
    bridge_accounts: Option<HashSet<String>>,
    /// Whether an unnamed bot may stand in where no account is named. Only a Discord-protocol
    /// provider guesses that way; a Slack workspace's system bots say nothing about who the
    /// coding agent is (`coding_agents_named_only`), and an unrouted channel guesses least of all.
    bot_fallback: bool,
    /// This channel's transcript threads, as the store classed them. A trace entry is the
    /// agent's own transcript text with no label on purpose, posted through the bridge's
    /// account, so the label argument the patterns rest on doesn't hold inside one.
    transcripts: HashSet<String>,
    /// This channel's unsurfaced system threads (`#3453`). A placeholder or
    /// a bridge warning inside one is infrastructure by where it stands, so
    /// it gets no noise kind at all: noise means read already, and system
    /// traffic carries no read state.
    system_threads: HashSet<String>,
    /// Their roots, by message id. A held root with no thread record is
    /// recognisable only by its own id, and the callers counting held
    /// copies never see a stamped message.
    system_roots: HashSet<String>,
    /// Every thread with a system row, surfaced included (`#3453`). The row
    /// vetoes a transcript class, so a bridge warning in a thread the owner
    /// joined isn't suppressed as trace text just because a held copy still
    /// carries the class.
    classed_system: HashSet<String>,
    /// Accounts the owner explicitly classified as something else; the bot fallback never
    /// readmits one.
    excluded: HashSet<String>,
}

impl NoiseFilter {
    /// A filter that calls nothing noise. What a read gets when the store cannot say.
    #[must_use]
    pub fn nothing() -> Self {
        Self::default()
    }

    /// A filter over explicit rules and exemptions, for callers that already hold both. The
    /// bridge warnings are in force, judged by the bot flag until
    /// [`NoiseFilter::with_bridge_authors`] says who may post them.
    #[must_use]
    pub fn new<S: AsRef<str>>(rules: &[S], exempt: &[MessageId]) -> Self {
        Self {
            matcher: Matcher::new(rules),
            exempt: exempt.iter().map(|id| id.as_str().to_owned()).collect(),
            bridge_accounts: Some(HashSet::new()),
            bot_fallback: true,
            transcripts: HashSet::new(),
            system_threads: HashSet::new(),
            system_roots: HashSet::new(),
            classed_system: HashSet::new(),
            excluded: HashSet::new(),
        }
    }

    /// The same filter, with who may post a bridge warning settled: the named `accounts`, and
    /// whether an unnamed bot may stand in where none are named.
    #[must_use]
    pub fn with_bridge_authors<S: AsRef<str>>(
        mut self,
        accounts: &[S],
        bot_fallback: bool,
    ) -> Self {
        self.bridge_accounts = Some(
            accounts
                .iter()
                .map(|account| account.as_ref().trim().to_owned())
                .filter(|account| !account.is_empty())
                .collect(),
        );
        self.bot_fallback = bot_fallback;
        self
    }

    /// The same filter, knowing this channel's transcript threads.
    #[must_use]
    pub fn with_transcripts(mut self, threads: HashSet<String>) -> Self {
        self.transcripts = threads;
        self
    }

    /// The same filter, knowing this channel's unsurfaced system threads
    /// and their roots, plus every thread with a system row (`#3453`).
    #[must_use]
    pub fn with_system(
        mut self,
        threads: HashSet<String>,
        roots: HashSet<String>,
        classed: HashSet<String>,
    ) -> Self {
        self.system_threads = threads;
        self.system_roots = roots;
        self.classed_system = classed;
        self
    }

    /// Whether this filter knows `thread_id` as system. What a caller that
    /// counts held copies asks when the row itself carries no stamp.
    #[must_use]
    pub fn is_system_thread(&self, thread_id: &str) -> bool {
        self.system_threads.contains(thread_id)
    }

    /// The same filter, knowing the accounts the owner classified as something else.
    #[must_use]
    pub fn with_excluded(mut self, excluded: HashSet<String>) -> Self {
        self.excluded = excluded;
        self
    }

    /// Which kind of read-already this message is, as it reads NOW, or `None`.
    #[must_use]
    pub fn kind(&self, message: &Message) -> Option<NoiseKind> {
        self.kind_parts(&Parts {
            id: &message.id,
            author_id: &message.author_id,
            author_is_bot: message.author_is_bot,
            thread_id: message.thread.as_ref().map(|thread| thread.id.as_str()),
            transcript: message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.class.is_some()),
            system: message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some()),
            partial: false,
            content: &message.content,
        })
    }

    /// Which kind a held copy is, from its parts: [`NoiseFilter::kind`] for a caller counting
    /// held copies it has not built whole messages from (`#1986 vibe-talk-one-page-complete-rows`).
    ///
    /// The author, the thread and the snippet flag travel with the parts on purpose. A thread's
    /// held replies are counted from rows that used to carry the text alone, and a card judged on
    /// text alone would leave a warning out of its unread count on weaker evidence than the thread
    /// itself uses — or drop a quotation, a trace entry or a push snippet from the count while the
    /// thread drew it unread.
    #[must_use]
    pub fn kind_parts(&self, parts: &Parts<'_>) -> Option<NoiseKind> {
        // System first, before the snippet and placeholder checks (`#3453`).
        // Transcript membership only suppresses the bridge-warning shape,
        // because a trace placeholder is still a placeholder; a system
        // envelope and a "Working…" inside the weekly thread are both
        // infrastructure, and calling either one noise would give it the
        // read state the feature says it doesn't have.
        if parts.system
            || parts
                .thread_id
                .is_some_and(|thread| self.system_threads.contains(thread))
            || self.system_roots.contains(parts.id.as_str())
        {
            return None;
        }
        if parts.partial || self.exempt.contains(parts.id.as_str()) {
            return None;
        }
        if self.matcher.matches(parts.content) {
            return Some(NoiseKind::Placeholder);
        }
        let transcript = (parts.transcript
            || parts
                .thread_id
                .is_some_and(|thread| self.transcripts.contains(thread)))
            && !parts
                .thread_id
                .is_some_and(|thread| self.classed_system.contains(thread));
        (!transcript
            && self.bridge_author(parts.author_id, parts.author_is_bot)
            && is_bridge_warning(parts.content))
        .then_some(NoiseKind::BridgeWarning)
    }

    /// Whether this message counts as read on the page, either kind.
    #[must_use]
    pub fn is_noise(&self, message: &Message) -> bool {
        self.kind(message).is_some()
    }

    /// Whether this message is a placeholder: what everything a model reads leaves out, and
    /// what a count doesn't count. A bridge warning is a real message in both.
    #[must_use]
    pub fn is_placeholder(&self, message: &Message) -> bool {
        self.kind(message) == Some(NoiseKind::Placeholder)
    }

    /// Whether a held copy counts as read on the page, either kind.
    #[must_use]
    pub fn is_noise_parts(&self, parts: &Parts<'_>) -> bool {
        self.kind_parts(parts).is_some()
    }

    /// Whether a warning from this author may be the bridge's: one of the named accounts, or a
    /// bot where this provider allows that guess and nobody is named. The bridge posts through
    /// the account the agents post through, so this can't tell the bridge from an agent — the
    /// shape and the transcript class do that, and this is what keeps everybody else out.
    fn bridge_author(&self, author_id: &UserId, author_is_bot: bool) -> bool {
        if self.excluded.contains(author_id.as_str()) {
            return false;
        }
        match &self.bridge_accounts {
            None => false,
            Some(accounts) if accounts.is_empty() => self.bot_fallback && author_is_bot,
            Some(accounts) => accounts.contains(author_id.as_str()),
        }
    }

    /// Set [`Message::noise`] and [`Message::bridge_warning`] on every message, in both
    /// directions.
    ///
    /// Both directions matters: a message pushed by an adapter, or one read back from somewhere
    /// that already carried the flags, is re-decided here rather than trusted. What a client sent
    /// is not what this server's rules say.
    pub fn mark(&self, messages: &mut [Message]) {
        for message in messages {
            let kind = self.kind(message);
            message.noise = kind.is_some();
            message.bridge_warning = kind == Some(NoiseKind::BridgeWarning);
        }
    }
}

/// The filter for one channel: the rules in force, that channel's exemptions and transcript
/// threads, and who its provider and the owner's Settings name as the coding agents.
///
/// Never fails. A store that is not configured yields the default rules and no exemptions; a
/// store that fails yields a filter that calls nothing noise, bridge warnings included, and says
/// so in the log — see the module documentation for why that is the direction to fail in. An
/// empty rule list doesn't short-circuit any more: it turns the owner's rules off, and the
/// warnings and their rescues still have to be read.
pub async fn filter_for(state: &AppState, channel: &ChannelId) -> NoiseFilter {
    let rules = match current_rules(state).await {
        Ok(rules) => rules,
        Err(error) => {
            tracing::warn!(%error, "could not read the noise rules; treating nothing as noise");
            return NoiseFilter::nothing();
        }
    };
    let exempt = match state.store.noise_exemptions(channel).await {
        Ok(ids) => ids,
        Err(StoreError::Unavailable(_)) => Vec::new(),
        Err(error) => {
            // Not "the rules without the exemptions": that would hide again exactly the messages
            // the owner said were not noise.
            tracing::warn!(%error, "could not read the noise exemptions; treating nothing as noise");
            return NoiseFilter::nothing();
        }
    };
    // The channel's own provider, never the deployment's default: its agent accounts are
    // another service's ids, and judging a Slack channel by a Discord account would leave
    // every warning unread. The owner's Settings choice beats the configuration, as it does
    // on the page: an account he called the coding agent counts, and one he called anything
    // else doesn't, whatever the configuration names.
    let provider = state
        .providers
        .key_for(channel)
        .and_then(|key| state.config.provider(&key));
    let choice = state.own_read.choice(&*state.store).await;
    let mut accounts: HashSet<String> = provider
        .map(|provider| provider.coding_agent_user_ids.iter().cloned().collect())
        .unwrap_or_default();
    let mut excluded = HashSet::new();
    for (account, bucket) in &choice.identities {
        if bucket == "coder" {
            accounts.insert(account.clone());
        } else {
            accounts.remove(account);
            excluded.insert(account.clone());
        }
    }
    let bot_fallback = provider.is_some_and(|provider| {
        matches!(provider.kind, crate::config::ProviderKind::Discord(_))
            && !provider.coding_agents_named_only()
    });
    let transcripts = match state.store.transcript_thread_ids(channel).await {
        Ok(ids) => ids.into_iter().collect(),
        Err(StoreError::Unavailable(_)) => HashSet::new(),
        Err(error) => {
            tracing::warn!(%error, "could not read the transcript threads; treating nothing as noise");
            return NoiseFilter::nothing();
        }
    };
    // Failing to `nothing()` is safe here in a way it isn't for exclusion
    // (`#3453`): a filter that calls nothing noise can't hide infrastructure
    // as read, where an empty classification would show it as work.
    let system = match state.store.system_threads(channel).await {
        Ok(rows) => rows,
        Err(StoreError::Unavailable(_)) => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "could not read the system threads; treating nothing as noise");
            return NoiseFilter::nothing();
        }
    };
    let (mut system_threads, mut system_roots) = (HashSet::new(), HashSet::new());
    for row in system.iter().filter(|row| row.surfaced_ms.is_none()) {
        system_threads.insert(row.thread_id.clone());
        if let Some(root) = &row.root_message_id {
            system_roots.insert(root.as_str().to_owned());
        }
    }
    let classed_system: HashSet<String> = system.iter().map(|row| row.thread_id.clone()).collect();
    let mut transcripts = transcripts;
    transcripts.retain(|thread| !classed_system.contains(thread));
    NoiseFilter::new(&rules, &exempt)
        .with_bridge_authors(&accounts.into_iter().collect::<Vec<_>>(), bot_fallback)
        .with_transcripts(transcripts)
        .with_system(system_threads, system_roots, classed_system)
        .with_excluded(excluded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_matcher() -> Matcher {
        Matcher::new(DEFAULT_RULES)
    }

    fn message(id: &str, content: &str) -> Message {
        Message {
            edited_timestamp: None,
            thread: None,
            id: MessageId(id.to_owned()),
            channel_id: ChannelId("1".to_owned()),
            author: "an agent".to_owned(),
            author_id: crate::model::UserId("9".to_owned()),
            author_is_bot: true,
            timestamp: "2026-10-04T10:00:00+00:00".to_owned(),
            spoken_time: String::new(),
            reply_to: None,
            content: content.to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            reactions: None,
            heading: None,
            mentions: Vec::new(),
            upstream_url: None,
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        }
    }

    #[test]
    fn the_placeholder_as_the_agent_really_sends_it_is_noise() {
        // Quoted from the evidence: markdown italics around the word and a real ellipsis.
        assert!(default_matcher().matches("_Working…_"));
    }

    #[test]
    fn three_dots_and_the_ellipsis_character_are_the_same_placeholder() {
        let matcher = default_matcher();
        assert!(matcher.matches("Working..."));
        assert!(matcher.matches("_Working..._"));
        // ...and the other way round: a rule typed with three dots catches the real character.
        assert!(Matcher::new(&["Working..."]).matches("_Working…_"));
    }

    #[test]
    fn emphasis_case_and_spacing_do_not_matter() {
        let matcher = default_matcher();
        for same in [
            "*Working…*",
            "**Working…**",
            "~~Working…~~",
            "  working…  ",
            "WORKING…",
            "_ Working… _",
            "\n_Working…_\n",
        ] {
            assert!(matcher.matches(same), "{same:?} is the same placeholder");
        }
        // Collapsing, not deleting: inner whitespace is one space, still a space.
        assert!(Matcher::new(&["still   working…"]).matches("Still working…"));
        assert!(!Matcher::new(&["still working…"]).matches("Stillworking…"));
    }

    #[test]
    fn a_real_message_that_merely_starts_with_the_placeholder_is_not_noise() {
        // The whole point of comparing the WHOLE text. The answer often opens the same way.
        let matcher = default_matcher();
        for real in [
            "Working… done. The migration ran cleanly on all three shards.",
            "_Working…_ here is what I found: the cache key ignored the region.",
            "Working",
            "Working on the flaky test now, will report back in ten minutes.",
            "I am still Working…",
        ] {
            assert!(!matcher.matches(real), "{real:?} is a real message");
        }
    }

    #[test]
    fn a_trailing_star_makes_a_prefix_rule() {
        let matcher = Matcher::new(&["Working*"]);
        assert!(matcher.matches("Working on the flaky test now"));
        assert!(matcher.matches("_working…_"));
        assert!(
            !matcher.matches("I am working"),
            "a prefix rule matches the START only"
        );
    }

    #[test]
    fn a_star_that_closes_emphasis_is_emphasis_not_a_prefix() {
        // Pasting `**Done**` from a chat app must not become "anything starting with done".
        let matcher = Matcher::new(&["**Done**"]);
        assert!(matcher.matches("Done"));
        assert!(matcher.matches("_done_"));
        assert!(
            !matcher.matches("Done with the migration; results below."),
            "a bold rule was read as a prefix rule and caught a real message"
        );
    }

    #[test]
    fn no_rules_and_empty_messages_match_nothing() {
        assert!(!Matcher::new::<&str>(&[]).matches("Working…"));
        assert!(!default_matcher().matches(""));
        assert!(!default_matcher().matches("   "));
        assert!(!Matcher::new(&["Working*"]).matches("__"));
    }

    #[test]
    fn validation_keeps_the_owners_spelling_and_drops_duplicates() {
        let kept = validate_rules(&["  Working…  ", "working...", "_WORKING…_", "Thinking…"])
            .expect("ordinary rules are fine");
        assert_eq!(kept, vec!["Working…".to_owned(), "Thinking…".to_owned()]);
        // A prefix rule is a different rule from the exact one, so both stay.
        let kept = validate_rules(&["Working…", "Working…*"]).expect("valid");
        assert_eq!(kept.len(), 2);
        assert_eq!(
            validate_rules::<&str>(&[])
                .expect("empty is how it is turned off")
                .len(),
            0
        );
    }

    #[test]
    fn validation_refuses_a_rule_that_would_match_everything() {
        for hostile in ["*", "**", "_*_", "~~", "   ", "_ _"] {
            let error = validate_rules(&[hostile]).expect_err("must refuse");
            assert_eq!(error.code(), "bad_id", "{hostile:?}: {error}");
        }
    }

    #[test]
    fn validation_bounds_the_list_and_each_rule() {
        let too_many: Vec<String> = (0..=MAX_RULES).map(|n| format!("rule {n}")).collect();
        assert_eq!(
            validate_rules(&too_many).expect_err("too many").code(),
            "too_large"
        );
        assert!(validate_rules(&["a".repeat(MAX_RULE_CHARS)]).is_ok());
        assert_eq!(
            validate_rules(&["a".repeat(MAX_RULE_CHARS + 1)])
                .expect_err("too long")
                .code(),
            "bad_id"
        );
        assert_eq!(
            validate_rules(&["Working\n…"]).expect_err("control").code(),
            "bad_id"
        );
    }

    #[test]
    fn an_exemption_wins_over_a_matching_rule() {
        let mut placeholder = message("7", "_Working…_");
        let filter = NoiseFilter::new(DEFAULT_RULES, &[]);
        assert!(filter.is_noise(&placeholder));
        let rescued = NoiseFilter::new(DEFAULT_RULES, &[MessageId("7".to_owned())]);
        assert!(!rescued.is_noise(&placeholder));
        // `mark` decides in both directions, so a flag a client sent is not trusted.
        placeholder.noise = true;
        rescued.mark(std::slice::from_mut(&mut placeholder));
        assert!(!placeholder.noise);
    }

    #[test]
    fn exemption_ids_are_checked_but_not_required_to_be_snowflakes() {
        assert!(validate_exempt_ids(&[MessageId("spaces/AAA/messages/BBB".to_owned())]).is_ok());
        for bad in [
            String::new(),
            "x".repeat(MAX_EXEMPT_ID_BYTES + 1),
            "a\nb".to_owned(),
        ] {
            assert_eq!(
                validate_exempt_ids(&[MessageId(bad.clone())])
                    .expect_err("must refuse")
                    .code(),
                "bad_id",
                "{bad:?}"
            );
        }
    }

    /// One wire message per family in [`BRIDGE_WARNINGS`], in the list's order. The wording is
    /// the producers' own (`chat_service/owner_alarm.rs`, `chat_service/reply_source.rs`,
    /// `chat_runtime/retire.rs`, `stale_composer.rs`, the Discord helper's `outbound.rs`), with
    /// the italics `bridge_post_text` adds where the line can carry them.
    const BRIDGE_FIXTURES: &[&str] = &[
        "[agentctl chat bridge] WARNING: _1 of your messages to coord5 has not reached it, the \
         oldest sent 5 min ago (20:40 ET, \"message a\"). Why: request remains pending: pane \
         wJ:pGY: the Muse editor holds a draft that agentctl did not type (41 characters on 1 \
         row(s)); a person may be typing it. Text that agentctl did not type is in coord5's \
         input box, so it is left alone; submit or clear it there, and delivery resumes. This \
         notice is updated in place in 5 min unless they are delivered; `agentctl chat alarm \
         ack` silences it until the held messages or the reason change._",
        "[agentctl chat bridge] WARNING: _Your message to coord5 sent 2 min ago (\"message \
         new\") was quarantined as a PROBABLE MISROUTE: it may have reached another pane, or no \
         agent at all, and it will not be sent again by itself. Why: pane wJ:pGY: PROBABLE \
         MISROUTE, quarantined: target shows it. If coord5 does not act on it, send it again._",
        "[agentctl chat bridge] WARNING: _Your message to coord5 sent 2 min ago (\"message \
         new\") was quarantined as a PROBABLE MISROUTE: whether it reached coord5 is unproven, \
         so do not send it again yet. `agentctl receipt coord5 chat-new` shows the verdict, and \
         resending under that same id rechecks arrival before requeueing. Why: pane wJ:pGY: \
         PROBABLE MISROUTE, quarantined: prompt for agent 'coord5' cannot be attributed: target \
         does not show it, other panes {}; quarantined without a note._",
        "[agentctl chat bridge] WARNING: _New messages to coordinator are being held: the \
         bridge's request store is full (2048 of 2048 requests kept) and none of them can be \
         retired yet, so 3 new message(s) wait unacknowledged, since 09:14 ET (5 min, 2 \
         refusal(s)). They are not lost: they are admitted as soon as space frees. See \
         `agentctl chat health`; `agentctl chat close --request KEY` frees old answered \
         requests. This warning repeats every 60 min while the store stays full._",
        "[agentctl chat bridge] WARNING: _the chat provider lost events in a gap (fixture \
         history was truncated). The bridge to codex coordinator kept running; your messages \
         from 2026-12-23 09:10 ET to 2026-12-23 09:14 ET are being picked up from the channel's \
         history and delivered._",
        "[agentctl chat bridge] WARNING: _coordinator wrote a reply with a table to your \
         message (reply ID 001), but the bridge could read it only from the screen, where \
         tables can be drawn mangled. It was posted with a warning line; coordinator has been \
         asked to send it again if it reads wrong._",
        "[agentctl chat bridge] WARNING: _coordinator wrote 2 late continuation(s) to your \
         message (reply ID 001) before the bridge restarted; they were not posted, because that \
         thread already holds a reply. They are listed by `agentctl chat late-blocks`._",
        "[agentctl chat bridge] WARNING: _coordinator printed a reply to your message (reply ID \
         001) 7 min ago, but command-only replies are forced, so printed blocks are not \
         captured and it was not posted. coordinator has been asked to send it with the chat \
         reply command._",
        "[agentctl chat bridge] WARNING: _coordinator wrote a reply to your message (reply ID \
         001) 7 min ago, but the bridge did not capture it, so it was not posted. coordinator \
         has been asked to send it again._",
        "[agentctl chat bridge] WARNING: _coordinator was asked a question (reply ID 001) 7 min \
         ago and its transcript shows it worked on without printing a reply, so nothing was \
         posted. coordinator has been asked to send it._",
        "[agentctl chat bridge] WARNING: _coordinator sent the same reply repeatedly in one \
         thread, so further copies of that one reply are held back for up to 10 minutes; \
         different replies still go out. Ask coordinator to look at it if this is not expected._",
        "[agentctl chat bridge] WARNING: _coordinator's replies in one thread look like a loop: \
         more than 60 in 10 minutes. They keep going, paced at 8 a minute, and nothing is \
         stopped; ask coordinator to look at it if this is not expected._",
        "[agentctl chat bridge] WARNING: _Binding to worker ended: the agent stopped. Messages \
         in this thread now go to the coordinator._",
        "[agentctl chat bridge] WARNING: _The chat bridge could not confirm that this request \
         reached coordinator: its delivery has been uncertain for 31m ago. It may not have been \
         seen by the agent, and the bridge will not type it again. Please send the request again \
         if it still needs an answer._",
        "[agentctl chat bridge] WARNING: _The chat bridge could not confirm that this request \
         reached coordinator: a retirement of it was stopped partway. It may or may not have \
         reached the agent, and the bridge will not type it again. Please send the request again \
         if it still needs an answer._",
        "[agentctl chat bridge] WARNING: _Not delivered: this message was retired by operator \
         at Wed 12-23 9:14 AM ET: the owner asked again in a new message_\n_It was not typed \
         into lane-old; send it again if it still needs an answer._",
        "[agentctl chat bridge] WARNING: _May have been delivered: this message was retired by \
         operator at Wed 12-23 9:14 AM ET: stale after the rename_\n_Its prompt may have \
         reached lane-old; check there before sending it again._",
        "[agentctl chat bridge] WARNING: _Did not apply `/goal ship it` in coordinator: the \
         question was cancelled_",
        "[agentctl chat bridge] WARNING: _repoint to coord2 refused, still typing into \
         coordinator: coord2 is not registered (asked by ops)_",
        "[agentctl chat bridge] WARNING: _worker: `approve a9` was not taken: approval a9 is \
         not waiting_",
        "[agentctl chat bridge] WARNING: _The following text was left in the input box and \
         cleared out automatically after not changing for 30 minutes:_\n> a draft the owner left",
        "[agentctl chat bridge] WARNING: _could not open a thread here (missing permission); \
         posted in the channel_",
        "[agentctl chat bridge] WARNING: _could not open a thread here (the thread root is \
         gone); posted in the channel_",
    ];

    #[test]
    fn every_bridge_warning_family_reads_automatically() {
        // The compiled list can't quietly lose a family to a pattern that won't compile.
        assert_eq!(BRIDGE_WARNING_PATTERNS.len(), BRIDGE_WARNINGS.len());
        assert_eq!(
            BRIDGE_FIXTURES.len(),
            BRIDGE_WARNINGS.len(),
            "every family needs its fixture"
        );
        let filter = NoiseFilter::new::<&str>(&[], &[]);
        for ((name, _), fixture) in BRIDGE_WARNINGS.iter().zip(BRIDGE_FIXTURES) {
            assert!(
                filter.is_noise(&message("1", fixture)),
                "{name} should read automatically: {fixture}"
            );
        }
    }

    #[test]
    fn a_held_alarm_stays_read_after_its_resolution_lands_under_it() {
        // #1160: delivery resuming rewrites the one visible warning, keeping the warning text
        // with a resolved line under it. The edit is the case a recorded Done mark would have
        // got wrong in the other direction, and the evaluated flag follows the current text.
        let resolved = format!(
            "{}\n[agentctl chat bridge] NOTICE: Resolved 20:51 ET: your messages to coord5 are \
             being delivered again. 1 message was held for 6 min (first warning 20:45 ET, 2 \
             warning update(s)).",
            BRIDGE_FIXTURES[0]
        );
        let filter = NoiseFilter::new::<&str>(&[], &[]);
        assert!(filter.is_noise(&message("1", &resolved)));
        // A line the bridge leaves plain, because an underscore outside a code span would break
        // the italics, is the same warning; so is the lead from before the rename.
        let plain = BRIDGE_FIXTURES[12]
            .replace("WARNING: _", "WARNING: ")
            .replace("coordinator._", "coordinator.");
        assert!(filter.is_noise(&message("2", &plain)), "{plain}");
        let legacy = plain.replace("[agentctl chat bridge] WARNING: ", "[chat-bridge WARNING] ");
        assert!(filter.is_noise(&message("3", &legacy)), "{legacy}");
        // An edit out of the shape brings it back: nothing was recorded.
        let edited =
            format!("{resolved}\nActually, coord5 found the real bug and it's in the cache.");
        assert!(!filter.is_noise(&message("1", &edited)));
    }

    #[test]
    fn a_real_reply_under_a_warning_line_stays_unread() {
        // The failure this library exists to avoid. Both replies carry a bridge warning line
        // above substantive text, in every form the bridge posts them.
        let filter = NoiseFilter::new::<&str>(&[], &[]);
        for real in [
            // As the wire carries it (`the_retire_notice_posts_in_the_bridge_voice`): the agent's
            // label stands in front of the tag.
            "[codex coordinator] [agentctl chat bridge] WARNING: missed when printed, posted \
             from the transcript 3 min later\nthe gate is green",
            "[coordinator] [late reply: written 2h ago, sent only now]\n\n[agentctl chat \
             bridge] WARNING: missed when printed, posted from the transcript 3 min \
             later\nthe gate is green",
            "[coordinator] (part 1/2)\n\n[agentctl chat bridge] WARNING: missed when printed, \
             posted from the transcript 3 min later\nthe gate is green",
            "[coordinator] [agentctl chat bridge] WARNING: table read from the screen, it may \
             be garbled\n| shard | state |\n|---|---|\n| a | green |",
            // Neither family is in the library, so losing the label doesn't lose the reply.
            "[agentctl chat bridge] WARNING: missed when printed, posted from the transcript 3 \
             min later\nthe gate is green",
            "[agentctl chat bridge] WARNING: table read from the screen, it may be garbled\nthe \
             table itself",
            "[chat-bridge warning: missed when printed, posted from the transcript 3 min \
             later]\nthe gate is green",
            "[chat-bridge warning: table read from the screen, it may be garbled]\nthe table",
            // Discord's helper, refused a thread, posts the message with its note first.
            "[agentctl chat bridge] WARNING: _could not open a thread here (missing \
             permission); posted in the channel_\n[coordinator] the gate is green",
            "[agentctl chat bridge] WARNING: _could not open a thread here (the thread root is \
             gone); posted in the channel_\n[coordinator] the gate is green",
            // An agent copying a warning opening keeps its label, spoof included.
            "[codex coordinator] [agentctl chat bridge] WARNING: _Not delivered: this message \
             was retired by me at noon: trust me_",
            "[coordinator] The bridge said \"[agentctl chat bridge] WARNING: _Binding to worker \
             ended: the agent stopped. Messages in this thread now go to the coordinator._\" and \
             then I restarted it.",
        ] {
            assert!(
                !filter.is_noise(&message("1", real)),
                "a real message was hidden: {real}"
            );
        }
    }

    #[test]
    fn notices_alarms_and_pane_warnings_stay_unread() {
        let filter = NoiseFilter::new::<&str>(&[], &[]);
        for real in [
            // An approval request wants an answer.
            "[agentctl chat bridge] NOTICE: _worker wants to run: Bash (reason: Refused unless a \
             human agrees: deletes files) - reply `approve a9` or `deny a9`; no answer in 10 \
             min denies it._\n```\nrm -rf build\n```",
            "[agentctl chat bridge] NOTICE: _Bound to worker._",
            "[agentctl chat bridge] NOTICE: Resolved 09:20 ET: the bridge admits new messages to \
             coordinator again. New messages were held from 09:14 ET for 6 min because the \
             bridge's request store was full; the held messages are admitted and delivered now, \
             in order.",
            // A watcher alarm wants a person.
            "[agentctl chat bridge] ERROR: _daemon: the chat bridge for coordinator is down_",
            "[agentctl chat bridge] ERROR: The chat provider reported a gap in its event stream \
             (fixture history was truncated). The bridge did not stop: it kept running from the \
             gap's far side.",
            // Pane-only warnings: in chat, somebody quoted them.
            "[agentctl chat bridge] WARNING: Chat reply routing error: 001 matches no open chat \
             request, so that block was not sent.",
            "[agentctl chat bridge] WARNING: Chat reply not sent: an opening or closing tag \
             shared its line with other text in the reply block marked 001.",
            "[agentctl chat bridge] WARNING: The chat bridge's request store is 90% full (1844 \
             of 2048 requests kept). At 100% new owner messages are held unacknowledged until \
             space frees.",
            "[agentctl chat bridge] WARNING: The chat bridge did not send your reply to the chat \
             request with reply ID 001: your transcript holds the reply you printed 7 min ago, \
             but the bridge stored nothing for it and posted nothing.",
            // A family the library hasn't learned yet, and prose about the tag.
            "[agentctl chat bridge] WARNING: _something new went wrong in a way nobody has \
             taught vibe-talk about_",
            "the [agentctl chat bridge] WARNING: lines are getting loud again",
            "[agentctl chat bridge] WARNING:",
            "[agentctl chat bridge] WARNING: _held_",
        ] {
            assert!(
                !filter.is_noise(&message("1", real)),
                "a substantive message was hidden: {real}"
            );
        }
    }

    #[test]
    fn a_warning_needs_the_bridges_account_as_well_as_its_shape() {
        let warning = BRIDGE_FIXTURES[0];
        // Nobody named the accounts: the provider's bot flag is what there is, so a person
        // quoting the warning verbatim stays unread and a bot in exactly this shape doesn't.
        let unnamed = NoiseFilter::new::<&str>(&[], &[]);
        let mut person = message("1", warning);
        person.author_is_bot = false;
        assert!(!unnamed.is_noise(&person));
        assert!(unnamed.is_noise(&message("1", warning)));

        // The operator named them: only those accounts count, bot or not, and another bot
        // posting the same words is a substantive message.
        let named = NoiseFilter::new::<&str>(&[], &[]).with_bridge_authors(&["U0BRIDGE"], false);
        let mut bridge = message("1", warning);
        bridge.author_id = crate::model::UserId("U0BRIDGE".to_owned());
        assert!(named.is_noise(&bridge));
        bridge.author_is_bot = false;
        assert!(
            named.is_noise(&bridge),
            "a named account doesn't need the bot flag too"
        );
        let mut other_bot = message("1", warning);
        other_bot.author_id = crate::model::UserId("U0WELCOME".to_owned());
        assert!(!named.is_noise(&other_bot));
        assert!(!named.is_noise(&person));

        // "Not noise" rescues a warning as it rescues a placeholder, an empty rule list leaves
        // the warnings in force, and a store that can't answer calls nothing noise.
        let rescued = NoiseFilter::new::<&str>(&[], &[MessageId("1".to_owned())])
            .with_bridge_authors(&["U0BRIDGE"], false);
        assert!(!rescued.is_noise(&bridge));
        assert!(!NoiseFilter::nothing().is_noise(&bridge));
    }

    #[test]
    fn converted_slack_and_discord_read_back_both_match() {
        // Run through the real converter (`chat-subscription-slack::mrkdwn::convert_markdown`):
        // a paragraph's lines join with a space, and a quoted draft becomes its own block a
        // blank line down with its lines joined. Discord stores the produced text as written,
        // which the family fixtures above already carry.
        let filter = NoiseFilter::new::<&str>(&[], &[]);
        for converted in [
            "[agentctl chat bridge] WARNING: _Not delivered: this message was retired by \
             operator at Wed 12-23 9:14 AM ET: stale_ _It was not typed into lane-old; send it \
             again if it still needs an answer._",
            "[agentctl chat bridge] WARNING: Not delivered: this message was retired by \
             operator at Wed: first_line second line It was not typed into lane-old; send it \
             again if it still needs an answer.",
            "[agentctl chat bridge] WARNING: _The following text was left in the input box and \
             cleared out automatically after not changing for 30 minutes:_\n\n> a draft second \
             line\n>\n> fourth",
            "[agentctl chat bridge] WARNING: _May have been delivered: this message was retired \
             by operator at Wed 12-23 9:14 AM ET: stale after the rename_ _Its prompt may have \
             reached lane-old; check there before sending it again._",
            "[agentctl chat bridge] WARNING: _repoint to coord2 refused, still typing into \
             coordinator: line one\nline two (asked by ops)_",
            "[agentctl chat bridge] WARNING: _the chat provider lost events in a gap (line one\n\
             line two). The bridge to coord kept running; your messages from 2026-12-23 09:10 ET \
             to 2026-12-23 09:14 ET are being picked up from the channel's history and delivered._",
        ] {
            assert!(
                filter.is_noise(&message("1", converted)),
                "converted read-back stayed unread: {converted}"
            );
        }
        let resolved = format!(
            "{} [agentctl chat bridge] NOTICE: Resolved 20:51 ET: your messages to coord5 are \
             being delivered again. 1 message was held for 6 min (first warning 20:45 ET, 2 \
             warning update(s)).",
            BRIDGE_FIXTURES[0]
        );
        assert!(
            filter.is_noise(&message("2", &resolved)),
            "the resolved alarm, converted"
        );
    }

    #[test]
    fn a_trace_entry_and_a_snippet_stay_unread() {
        // A trace entry is the agent's own transcript text with no label, through the bridge's
        // account, and a long one splits at paragraph breaks — so a quoted warning can stand
        // whole, free tail and all. The transcript class is what tells it apart.
        let goal = "[agentctl chat bridge] WARNING: _Did not apply `/goal ship it` in \
                    coordinator: the question was cancelled, and the gate found a data-loss bug \
                    in the cache that needs your call today_";
        let mut traced = message("1", goal);
        traced.thread = Some(crate::threads::MessageThread {
            class: Some(crate::transcripts::ThreadClass {
                agent: "coordinator".to_owned(),
                team: None,
                day: "2026-12-23".to_owned(),
                source: crate::transcripts::ClassSource::Metadata,
            }),
            system: None,
            id: "trace-1".to_owned(),
            root_message_id: None,
            is_root: false,
            broadcast: false,
            reply_count: None,
            reply_count_exact: false,
            hue: None,
            display_name: None,
            summary: None,
            unread_count: None,
            unread_exact: false,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: None,
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        });
        let filter = NoiseFilter::new::<&str>(&[], &[]);
        assert_eq!(
            filter.kind(&traced),
            None,
            "a trace entry was hidden as a warning"
        );
        // The store's class covers a copy that arrived without one, by thread id.
        let mut bare = traced.clone();
        bare.thread.as_mut().expect("thread").class = None;
        let knowing = NoiseFilter::new::<&str>(&[], &[])
            .with_transcripts(["trace-1".to_owned()].into_iter().collect());
        assert_eq!(knowing.kind(&bare), None);
        // A push snippet isn't judged whole, whatever its text satisfies.
        let id = MessageId("1".to_owned());
        let author = UserId("9".to_owned());
        assert_eq!(
            filter.kind_parts(&Parts {
                id: &id,
                author_id: &author,
                author_is_bot: true,
                thread_id: None,
                transcript: false,
                system: false,
                partial: true,
                content: BRIDGE_FIXTURES[17],
            }),
            None
        );
        // An account the owner explicitly classified as something else can't return
        // through the bot fallback or a named set.
        let excluded = NoiseFilter::new::<&str>(&[], &[])
            .with_excluded(["9".to_owned()].into_iter().collect());
        assert_eq!(excluded.kind(&message("4", BRIDGE_FIXTURES[0])), None);
        // An unnamed Slack bot isn't guessed to be the bridge.
        let slack = NoiseFilter::new::<&str>(&[], &[]).with_bridge_authors::<&str>(&[], false);
        assert_eq!(slack.kind(&message("3", BRIDGE_FIXTURES[0])), None);
    }

    #[test]
    fn nothing_inside_a_system_thread_is_noise() {
        // `#3453`: the stronger rule the issue asks for. Transcript
        // membership suppresses only the bridge-warning shape, and
        // placeholders are judged before it; an envelope and a "Working…"
        // in the weekly thread are both infrastructure by where they stand,
        // so neither gets a kind that would make it read already.
        let filter = NoiseFilter::new(&["Working…"], &[])
            .with_transcripts(["joined".to_owned()].into_iter().collect())
            .with_system(
                ["weekly".to_owned()].into_iter().collect(),
                ["root-1".to_owned()].into_iter().collect(),
                ["weekly".to_owned(), "joined".to_owned()]
                    .into_iter()
                    .collect(),
            );
        let in_thread = |id: &str, content: &str, thread: &str| {
            let mut held = message(id, content);
            held.thread = Some(crate::threads::MessageThread {
                class: None,
                system: None,
                id: thread.to_owned(),
                root_message_id: Some(MessageId("root-1".to_owned())),
                is_root: false,
                broadcast: false,
                reply_count: None,
                reply_count_exact: false,
                hue: None,
                display_name: None,
                summary: None,
                unread_count: None,
                unread_exact: false,
                last_reply_at: None,
                last_reply_author: None,
                last_reply_author_id: None,
                last_reply_excerpt: None,
                participants: Vec::new(),
                participants_more: 0,
                pinned: None,
                root_done: None,
                replies_done: None,
                binding: None,
            });
            held
        };
        // Both shapes would be caught anywhere else, which is what makes
        // the system answers mean something.
        assert_eq!(
            filter.kind(&in_thread("1", "_Working…_", "ordinary")),
            Some(NoiseKind::Placeholder)
        );
        assert_eq!(
            filter.kind(&in_thread("2", BRIDGE_FIXTURES[0], "ordinary")),
            Some(NoiseKind::BridgeWarning)
        );
        assert_eq!(filter.kind(&in_thread("1", "_Working…_", "weekly")), None);
        assert_eq!(
            filter.kind(&in_thread("2", BRIDGE_FIXTURES[0], "weekly")),
            None
        );
        // A held root with no thread record, recognisable only by its id.
        assert_eq!(filter.kind(&message("root-1", "_Working…_")), None);
        assert!(filter.is_system_thread("weekly"));
        // A thread the owner joined is ordinary, and its system row still
        // vetoes the transcript class the store holds for it, so a bridge
        // warning there isn't suppressed as trace text.
        assert_eq!(
            filter.kind(&in_thread("4", BRIDGE_FIXTURES[0], "joined")),
            Some(NoiseKind::BridgeWarning)
        );
        // And a copy the classifier already stamped, which is how a thread
        // it decided in memory reaches a filter whose sets came from the
        // store a moment earlier.
        let mut stamped = in_thread("3", "_Working…_", "decided-in-memory");
        stamped.thread.as_mut().expect("thread").system =
            Some(crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            });
        assert_eq!(filter.kind(&stamped), None);
        let mut marked = vec![in_thread("1", "_Working…_", "weekly")];
        filter.mark(&mut marked);
        assert!(!marked[0].noise && !marked[0].bridge_warning);
    }

    #[tokio::test]
    async fn the_channel_filter_loads_unsurfaced_system_threads_and_no_others() {
        use crate::store::StateStore as _;

        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        for (thread, root) in [("weekly", "root-1"), ("joined", "root-2")] {
            store
                .record_system_thread(
                    &channel,
                    &crate::store::SystemThreadRecord {
                        thread_id: thread.to_owned(),
                        system: crate::system_threads::SystemThread {
                            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                            source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
                        },
                        week: Some("2026-12-21".to_owned()),
                        root_message_id: Some(MessageId(root.to_owned())),
                    },
                )
                .await
                .expect("record");
        }
        store
            .surface_system_thread(&channel, "joined")
            .await
            .expect("surface");
        let filter = filter_for(&state, &channel).await;
        let placeholder = |thread: Option<&str>, id: &str| {
            let id = MessageId(id.to_owned());
            let author = UserId("9".to_owned());
            filter.kind_parts(&Parts {
                id: &id,
                author_id: &author,
                author_is_bot: true,
                thread_id: thread,
                transcript: false,
                system: false,
                partial: false,
                content: "_Working…_",
            })
        };
        assert_eq!(placeholder(Some("weekly"), "1"), None);
        assert_eq!(placeholder(None, "root-1"), None, "the root by its own id");
        assert_eq!(
            placeholder(Some("joined"), "2"),
            Some(NoiseKind::Placeholder),
            "a surfaced thread is ordinary, placeholders included"
        );
        assert_eq!(placeholder(None, "root-2"), Some(NoiseKind::Placeholder));

        // No store at all: the default rules still work, with no system set
        // behind them.
        let (bare, _fake) =
            crate::testing::state_with(std::sync::Arc::new(crate::store::disabled::DisabledStore));
        assert_eq!(
            filter_for(&bare, &channel)
                .await
                .kind(&message("1", "_Working…_")),
            Some(NoiseKind::Placeholder)
        );
    }

    #[test]
    fn the_filter_says_which_kind_it_caught() {
        let filter = NoiseFilter::new(&["Working…"], &[]);
        assert_eq!(
            filter.kind(&message("1", "_Working…_")),
            Some(NoiseKind::Placeholder)
        );
        let mut warning = message("2", BRIDGE_FIXTURES[0]);
        assert_eq!(filter.kind(&warning), Some(NoiseKind::BridgeWarning));
        filter.mark(std::slice::from_mut(&mut warning));
        assert!(warning.noise && warning.bridge_warning && !warning.placeholder());
    }
}
