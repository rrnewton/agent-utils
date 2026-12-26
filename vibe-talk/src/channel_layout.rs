//! A channel view's layout before its bodies. `#2426 vibe-talk-sparse-loading-program`, slice R5a.
//!
//! # Why this exists
//!
//! The page holds a small window of a channel and draws what lies beyond it as a gap. To stand a
//! gap at its real height, place a far message in the scroll, or read around a message it has
//! never held, the page needs each message's id and size before its body, for the whole view,
//! cheaply. The thread view has this already (`crate::thread_layout`, `#2385`); this is the same
//! for a channel's Main and All, sized for tens of thousands of messages: chunks of the view,
//! newest first, as parallel arrays rather than one object per message.
//!
//! # What it answers
//!
//! `GET /api/v1/channels/{id}/layout?view=main|flat&before=<message id>&limit=<n>`: the view's
//! messages older than `before` (the newest when absent), at most `limit`, newest first, each with
//! its stored body's length and lines, its author and a word of flags; how many messages the view
//! has (`total`) and whether that is all of them (`total_exact`); and how many are newer than the
//! chunk (`newer`), so every entry's place in the whole view is known without a stored ordinal.
//! Answered from this server's own copy and nothing else: no read of the chat service begins for
//! it, inline or behind (`tests/state_sync.rs`).
//!
//! # The flags
//!
//! What the page needs to price a row it does not hold exactly as it prices one it does: whether
//! the body folds (`long`), lists a file (`attachments`), heads a thread (`root`); and what the
//! page's read modes and grouping read: the reader's archive (`done`), this server's noise rules
//! (`noise`, decided at read time as every read decides it, `crate::noise`), a blank body by the
//! page's own rule (`blank`, the rule read from the page's source) and a reaction (`reacted`).
//! `partial` says only a pushed snippet is held, so the length is a lower bound. The bits above
//! the last are reserved and always zero (the contract caps the word at 1023).
//!
//! Bit 9, `system`, was reserved before anything set it (`#3453
//! vibe-talk-system-messages`). Layout marks system rows rather than
//! leaving the page to guess: server-side filtering covers the hidden
//! state, but a shown placeholder still needs the third read state, since
//! a row that's neither done nor noise otherwise reads as unread to gap
//! pricing, unread navigation and fold-read alike. Reserving it in the
//! contract slice is what makes that safe to set later — the generated
//! validators refuse a word above the cap, so a bit added in `#3470` would
//! make every page loaded before that build refuse the whole layout
//! answer, while a bit reserved now only refuses tabs older than this
//! contract. `#3470` sets it on the system rows a read with
//! `include_system=true` carries, and such a row carries neither `done`
//! nor `noise`, because system traffic has no read state and the noise
//! rules return no kind for it. The thread layout's flags are an object
//! rather than a capped word, and unknown properties are permitted, so it
//! needs no reservation; its replies all belong to the thread the request
//! named, and that thread's stamp comes with the thread read itself.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::cache::{CachedMessage, LayoutRead};
use crate::classification::Classification;
use crate::contract::{ChannelLayoutAsOf, ChannelLayoutEntries, ChannelLayoutResponse};
use crate::model::{ChannelId, Message, UserId};
use crate::noise::NoiseFilter;
use crate::threads::TimelineView;

/// How many messages a chunk carries when the request does not say: enough to price a long
/// scroll back exactly from one read, about 75 KB of JSON before compression.
pub const DEFAULT_LIMIT: usize = 2_000;

/// The most messages one chunk carries.
pub const MAX_LIMIT: usize = 5_000;

/// The body is longer than the page's fold threshold.
pub const FLAG_LONG: u16 = 1 << 0;
/// The body lists a shared file or an embed.
pub const FLAG_ATTACHMENTS: u16 = 1 << 1;
/// The message heads a thread with replies (the page's `headsThread`).
pub const FLAG_ROOT: u16 = 1 << 2;
/// The reader has archived it (Done).
pub const FLAG_DONE: u16 = 1 << 3;
/// Only a pushed snippet of the body is held: `length_utf16` is a lower bound.
pub const FLAG_PARTIAL: u16 = 1 << 4;
/// The author is a bot.
pub const FLAG_BOT: u16 = 1 << 5;
/// This server's noise rules call it noise.
pub const FLAG_NOISE: u16 = 1 << 6;
/// The body is blank by the page's own rule (`BLANK_TEXT`).
pub const FLAG_BLANK: u16 = 1 << 7;
/// Somebody reacted to it (a reaction with a count above zero).
pub const FLAG_REACTED: u16 = 1 << 8;
/// The message stands in one of this server's own infrastructure threads
/// (`#3453`). Reserved by the contract slice and set by nobody yet; see the
/// module doc for why the reservation couldn't wait, and for the `done`
/// and `noise` bits a system row never carries beside it.
pub const FLAG_SYSTEM: u16 = 1 << 9;
/// Every bit in use or reserved by name; the rest are zero. The contract's `maximum` for a flag word.
pub const FLAGS_IN_USE: u16 = (1 << 10) - 1;

/// The page's source that says what a blank body is (`BLANK_TEXT`), read at build time so this
/// server's `blank` bit follows the page's rule rather than a copy of it.
const PAGE_MESSAGE_SOURCE: &str = include_str!("../web/src/present/rows/message.ts");

/// JavaScript's `\s` (ECMAScript WhiteSpace and LineTerminator), which `BLANK_TEXT` names. Not
/// Rust's `char::is_whitespace`: the two differ at U+0085 and U+FEFF.
fn javascript_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// What `BLANK_TEXT`'s character class allows: JavaScript's `\s`, and the ranges it lists.
#[derive(Debug, PartialEq, Eq)]
pub struct BlankRule {
    /// Whether the class names `\s`.
    pub space: bool,
    /// The `\uXXXX` characters and `\uXXXX-\uXXXX` ranges it lists, inclusive.
    pub ranges: Vec<(char, char)>,
}

impl BlankRule {
    /// Whether `c` is allowed in a blank body.
    #[must_use]
    pub fn allows(&self, c: char) -> bool {
        (self.space && javascript_space(c))
            || self
                .ranges
                .iter()
                .any(|(low, high)| (*low..=*high).contains(&c))
    }
}

/// The line of the page's source that defines `BLANK_TEXT`, if it has one.
#[must_use]
pub fn blank_text_line(source: &str) -> Option<&str> {
    source
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("const BLANK_TEXT = "))
}

/// `BLANK_TEXT`'s rule from the page's source: the form `/^[CLASS]*$/u`, its class made of `\s`,
/// `\uXXXX` and `\uXXXX-\uXXXX`. Anything else is refused, so a change the parser cannot follow
/// fails the tests rather than drifting.
///
/// # Errors
///
/// What did not parse, in words.
pub fn parse_blank_rule(source: &str) -> Result<BlankRule, String> {
    let line = blank_text_line(source).ok_or("no `const BLANK_TEXT = ` line")?;
    let class = line
        .strip_prefix("const BLANK_TEXT = /^[")
        .and_then(|rest| rest.strip_suffix("]*$/u;"))
        .ok_or_else(|| format!("not of the form /^[...]*$/u: {line}"))?;
    let mut rule = BlankRule {
        space: false,
        ranges: Vec::new(),
    };
    let mut rest = class;
    let unicode = |text: &str| -> Result<(char, usize), String> {
        let hex = text
            .strip_prefix("\\u")
            .and_then(|digits| digits.get(..4))
            .ok_or_else(|| format!("expected \\uXXXX at {text}"))?;
        let code = u32::from_str_radix(hex, 16).map_err(|e| format!("{hex}: {e}"))?;
        let c = char::from_u32(code).ok_or_else(|| format!("{hex} is not a character"))?;
        Ok((c, 6))
    };
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("\\s") {
            rule.space = true;
            rest = after;
            continue;
        }
        let (low, used) = unicode(rest)?;
        rest = &rest[used..];
        if let Some(after) = rest.strip_prefix('-') {
            let (high, used) = unicode(after)?;
            rule.ranges.push((low, high));
            rest = &after[used..];
        } else {
            rule.ranges.push((low, low));
        }
    }
    Ok(rule)
}

/// The rule in force, from the page's source as built. Should the source ever not parse (the
/// tests refuse such a build), a blank body is JavaScript's `\s` alone.
static BLANK_RULE: LazyLock<BlankRule> = LazyLock::new(|| {
    parse_blank_rule(PAGE_MESSAGE_SOURCE).unwrap_or(BlankRule {
        space: true,
        ranges: Vec::new(),
    })
});

/// Whether `content` is blank by the page's `BLANK_TEXT` (an empty body is).
#[must_use]
pub fn is_blank(content: &str) -> bool {
    content.chars().all(|c| BLANK_RULE.allows(c))
}

/// Whether `message` heads a thread with replies, as the page's `headsThread` says: a root whose
/// reply count is not zero (an unknown count counts as zero).
#[must_use]
pub fn heads_thread(message: &Message) -> bool {
    message
        .thread
        .as_ref()
        .is_some_and(|thread| thread.is_root && thread.reply_count.unwrap_or(0) != 0)
}

/// One message's flag word. A system row (`#3453`, by `classification`, which takes no display
/// flag) carries the system bit and no Done, noise or blank bit: it has no read state to price
/// folded, so a shown one stands at full height and a page can tell it from unread work.
#[must_use]
pub fn flags(
    row: &CachedMessage,
    done: &HashSet<String>,
    noise: &NoiseFilter,
    classification: &Classification,
) -> u16 {
    let message = &row.message;
    let length = message.content.encode_utf16().count();
    let mut word = 0;
    let mut set = |bit: u16, on: bool| {
        if on {
            word |= bit;
        }
    };
    set(
        FLAG_LONG,
        u64::try_from(length).unwrap_or(u64::MAX) > crate::thread_layout::LONG_OVER_UTF16,
    );
    set(
        FLAG_ATTACHMENTS,
        crate::thread_layout::lists_a_file(&message.content),
    );
    set(FLAG_ROOT, heads_thread(message));
    let system = classification.is_system_message(message);
    set(FLAG_SYSTEM, system);
    set(FLAG_DONE, !system && done.contains(message.id.as_str()));
    set(FLAG_PARTIAL, row.content_partial);
    set(FLAG_BOT, message.author_is_bot);
    set(
        FLAG_NOISE,
        !system
            && noise.is_noise_parts(&crate::noise::Parts {
                id: &message.id,
                author_id: &message.author_id,
                author_is_bot: message.author_is_bot,
                thread_id: message.thread.as_ref().map(|thread| thread.id.as_str()),
                transcript: message
                    .thread
                    .as_ref()
                    .is_some_and(|thread| thread.class.is_some()),
                // The cache never holds a system stamp (`#3453`); the classification
                // is what recognises a held row, roots included.
                system,
                partial: row.content_partial,
                content: &message.content,
            }),
    );
    set(FLAG_BLANK, !system && is_blank(&message.content));
    set(
        FLAG_REACTED,
        message
            .reactions
            .as_ref()
            .is_some_and(|list| list.iter().any(|reaction| reaction.count > 0)),
    );
    word
}

/// What an answer is built from beside the copy's read.
pub struct Marks<'a> {
    /// The reader's archived message ids in this channel.
    pub done: &'a HashSet<String>,
    /// This server's noise rules for the channel.
    pub noise: &'a NoiseFilter,
    /// The channel's classification (`#3453`), for the system set the flags read.
    pub classification: &'a Classification,
}

/// The answer for `view` of `channel_id` from the copy's `read`.
#[must_use]
pub fn answer(
    channel_id: ChannelId,
    view: TimelineView,
    read: &LayoutRead,
    marks: &Marks<'_>,
) -> ChannelLayoutResponse {
    let mut authors: Vec<UserId> = Vec::new();
    let mut author_index: HashMap<String, u32> = HashMap::new();
    let mut entries = ChannelLayoutEntries::default();
    let mut previous_ms: Option<i64> = None;
    for row in &read.rows {
        let message = &row.message;
        entries.ids.push(message.id.clone());
        entries.created_ms.push(match previous_ms {
            None => row.created_ms,
            Some(before) => row.created_ms.saturating_sub(before),
        });
        previous_ms = Some(row.created_ms);
        entries
            .length_utf16
            .push(u64::try_from(message.content.encode_utf16().count()).unwrap_or(u64::MAX));
        let breaks = message.content.matches('\n').count();
        entries
            .lines
            .push(u64::try_from(breaks).unwrap_or(u64::MAX).saturating_add(1));
        let next = u32::try_from(authors.len()).unwrap_or(u32::MAX);
        let index = *author_index
            .entry(message.author_id.0.clone())
            .or_insert_with(|| {
                authors.push(message.author_id.clone());
                next
            });
        entries.author.push(index);
        entries
            .flags
            .push(flags(row, marks.done, marks.noise, marks.classification));
    }
    ChannelLayoutResponse {
        channel_id,
        view,
        total: Some(read.total),
        total_exact: read.exact,
        newer: read.newer,
        more_before: read.more_before,
        reaches_start: read.reaches_start,
        as_of: read
            .newest
            .as_ref()
            .map(|(newest_id, observed_ms)| ChannelLayoutAsOf {
                newest_id: newest_id.clone(),
                observed_ms: *observed_ms,
            }),
        authors,
        entries,
    }
}

/// The answer when the copy may not answer for the view at all: no entries, and a null total,
/// which says "cannot say", never "no messages".
#[must_use]
pub fn empty(channel_id: ChannelId, view: TimelineView) -> ChannelLayoutResponse {
    ChannelLayoutResponse {
        channel_id,
        view,
        total: None,
        total_exact: false,
        newer: 0,
        more_before: false,
        reaches_start: false,
        as_of: None,
        authors: Vec::new(),
        entries: ChannelLayoutEntries::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MessageId, Reaction};

    fn row(id: &str, content: &str) -> CachedMessage {
        let mut message = crate::cache::fixtures::message(id, "ann", content, 1_700_000_000_000);
        message.author_id = UserId("7".into());
        CachedMessage {
            message,
            created_ms: 1_700_000_000_000,
            observed_ms: 1_700_000_000_500,
            content_partial: false,
            vouched_ms: None,
        }
    }

    fn word(row: &CachedMessage) -> u16 {
        flags(
            row,
            &HashSet::new(),
            &NoiseFilter::nothing(),
            &Classification::empty(&ChannelId("100".into())),
        )
    }

    /// `BLANK_TEXT` as the page defines it today. A change to it fails here first, so whoever
    /// changes the page's rule sees that this server's `blank` bit follows it (it reads the line,
    /// it does not copy it) and checks the parser still understands the new form.
    #[test]
    fn the_blank_rule_is_read_from_the_page_and_pinned_here() {
        assert_eq!(
            blank_text_line(PAGE_MESSAGE_SOURCE),
            Some("const BLANK_TEXT = /^[\\s\\u200b-\\u200d\\u2060]*$/u;"),
            "the page's BLANK_TEXT changed: check parse_blank_rule follows it, then update this pin"
        );
        let rule = parse_blank_rule(PAGE_MESSAGE_SOURCE).expect("the page's BLANK_TEXT parses");
        assert!(rule.space);
        assert_eq!(*BLANK_RULE, rule, "the rule in force is the page's");
    }

    #[test]
    fn a_blank_body_is_what_the_page_calls_blank() {
        let rule = parse_blank_rule(PAGE_MESSAGE_SOURCE).expect("parses");
        // Every character the class lists, by the rule read from the page: none hand-copied.
        for (low, high) in &rule.ranges {
            assert!(is_blank(&format!("{low}{high} \n")), "{low:?}..{high:?}");
        }
        assert!(is_blank(""));
        assert!(is_blank(" \t\r\n\u{00a0}\u{feff}"));
        assert!(
            !is_blank("\u{0085}"),
            "NEL is Rust whitespace, not JavaScript's \\s"
        );
        assert!(!is_blank(" a "));
        assert!(word(&row("1", "  ")) & FLAG_BLANK != 0);
        assert!(word(&row("2", "hello")) & FLAG_BLANK == 0);
    }

    #[test]
    fn a_class_the_parser_cannot_follow_is_refused() {
        for line in [
            "const BLANK_TEXT = /^[\\s\\p{Zs}]*$/u;",
            "const BLANK_TEXT = /^\\s*$/;",
            "const BLANK_TEXT = /^[\\s\\u20]*$/u;",
        ] {
            assert!(parse_blank_rule(line).is_err(), "{line}");
        }
        assert!(parse_blank_rule("no rule here").is_err());
    }

    #[test]
    fn each_flag_is_its_own_bit() {
        let long = "x".repeat(281);
        assert_eq!(word(&row("1", &long)) & FLAG_LONG, FLAG_LONG);
        assert_eq!(word(&row("1", &"x".repeat(280))) & FLAG_LONG, 0);
        let file = format!("see\n{} report.pdf", crate::slack::files::FILE_MARK);
        assert_eq!(word(&row("1", &file)) & FLAG_ATTACHMENTS, FLAG_ATTACHMENTS);
        let mut partial = row("1", "snip");
        partial.content_partial = true;
        assert_eq!(word(&partial), FLAG_PARTIAL);
        let mut bot = row("1", "beep");
        bot.message.author_is_bot = true;
        assert_eq!(word(&bot), FLAG_BOT);
        let done: HashSet<String> = ["9".to_owned()].into();
        assert_eq!(
            flags(
                &row("9", "x"),
                &done,
                &NoiseFilter::nothing(),
                &Classification::empty(&ChannelId("100".into()))
            ),
            FLAG_DONE
        );
        let noise = NoiseFilter::new(&["ack"], &[]);
        assert_eq!(
            flags(
                &row("3", "ack"),
                &HashSet::new(),
                &noise,
                &Classification::empty(&ChannelId("100".into()))
            ) & FLAG_NOISE,
            FLAG_NOISE
        );
        let exempt = NoiseFilter::new(&["ack"], &[MessageId("3".into())]);
        assert_eq!(
            flags(
                &row("3", "ack"),
                &HashSet::new(),
                &exempt,
                &Classification::empty(&ChannelId("100".into()))
            ) & FLAG_NOISE,
            0
        );
        assert_eq!(word(&row("1", "plain")), 0);
        // `#3453`: bit 9 is reserved for system rows and nothing sets it
        // yet, whatever else a row is. The cap moved with the reservation,
        // so a page from this build accepts the bit when `#3470` sets it.
        assert_eq!(word(&row("9", &long)) & FLAG_SYSTEM, 0);
        const {
            assert!(
                FLAG_SYSTEM == 512 && FLAGS_IN_USE == 1023 && FLAG_SYSTEM << 1 == FLAGS_IN_USE + 1
            )
        };
    }

    #[test]
    fn a_reaction_counts_only_with_a_count_above_zero() {
        let reaction = |count| Reaction {
            emoji: "👀".into(),
            custom: false,
            custom_id: None,
            count,
            owner_reacted: false,
        };
        let mut none = row("1", "x");
        none.message.reactions = Some(vec![reaction(0)]);
        assert_eq!(word(&none) & FLAG_REACTED, 0, "a count of 0 is no reaction");
        let mut one = row("1", "x");
        one.message.reactions = Some(vec![reaction(0), reaction(2)]);
        assert_eq!(word(&one) & FLAG_REACTED, FLAG_REACTED);
        let mut empty = row("1", "x");
        empty.message.reactions = Some(Vec::new());
        assert_eq!(word(&empty) & FLAG_REACTED, 0);
    }

    #[test]
    fn a_root_heads_a_thread_only_with_replies() {
        let mut root = row("1", "x");
        let mut thread = crate::cache::fixtures::reply("1", "1", "x", 0)
            .thread
            .expect("a reply has a thread");
        thread.is_root = true;
        thread.reply_count = Some(2);
        root.message.thread = Some(thread);
        assert_eq!(word(&root) & FLAG_ROOT, FLAG_ROOT);
        let mut potential = root.clone();
        if let Some(thread) = potential.message.thread.as_mut() {
            thread.reply_count = Some(0);
        }
        assert_eq!(word(&potential) & FLAG_ROOT, 0);
        let mut unknown = root.clone();
        if let Some(thread) = unknown.message.thread.as_mut() {
            thread.reply_count = None;
        }
        assert_eq!(
            word(&unknown) & FLAG_ROOT,
            0,
            "an unknown count counts as zero"
        );
    }

    #[test]
    fn an_answer_is_columns_newest_first_with_deltas_and_authors_once() {
        let mut a = row("30", "three\nlines\nhere");
        a.created_ms = 3_000;
        let mut b = row("20", "two");
        b.created_ms = 2_000;
        b.message.author_id = UserId("8".into());
        let mut c = row("10", "one");
        c.created_ms = 1_500;
        let read = LayoutRead {
            rows: vec![a, b, c],
            more_before: true,
            total: 7,
            newer: 4,
            exact: true,
            reaches_start: false,
            newest: Some((MessageId("90".into()), 9_999)),
            steps: crate::cache::LayoutSteps::default(),
        };
        let done = HashSet::new();
        let noise = NoiseFilter::nothing();
        let classification = Classification::empty(&ChannelId("100".into()));
        let answer = answer(
            ChannelId("100".into()),
            TimelineView::Main,
            &read,
            &Marks {
                done: &done,
                noise: &noise,
                classification: &classification,
            },
        );
        let ids: Vec<&str> = answer.entries.ids.iter().map(|id| id.0.as_str()).collect();
        assert_eq!(ids, ["30", "20", "10"]);
        assert_eq!(answer.entries.created_ms, [3_000, -1_000, -500]);
        assert_eq!(answer.entries.lines, [3, 1, 1]);
        assert_eq!(answer.entries.length_utf16, [16, 3, 3]);
        assert_eq!(answer.entries.author, [0, 1, 0]);
        assert_eq!(answer.authors, [UserId("7".into()), UserId("8".into())]);
        assert_eq!(
            (answer.total, answer.newer, answer.total_exact),
            (Some(7), 4, true)
        );
        assert!(answer.more_before && !answer.reaches_start);
        let refused = empty(ChannelId("100".into()), TimelineView::Flat);
        assert_eq!(refused.total, None, "a refusal says nothing, not zero");
        assert!(refused.entries.ids.is_empty() && refused.as_of.is_none());
    }

    #[tokio::test]
    async fn a_system_row_carries_bit_nine_and_no_reading_bit() {
        // `#3453`: Done, noise and blank would each fold or grey the row, and system
        // traffic has no read state in either state. Bit 9, reserved by the
        // contract slice, is what tells a page so.
        let store = crate::store::fake::FakeStore::new();
        let channel = ChannelId("100".into());
        let mut root = row("9", "  ");
        let mut thread = crate::cache::fixtures::reply("9", "weekly", "x", 0)
            .thread
            .expect("a thread");
        thread.is_root = true;
        thread.reply_count = Some(0);
        root.message.thread = Some(thread);
        root.message.content = crate::system_threads::glossary_definition_title("2026-12-21");
        let mut classification = Classification::empty(&channel);
        classification
            .observe_messages(&store, std::slice::from_ref(&root.message), false)
            .await
            .expect("derived");
        assert!(classification.is_system("weekly"));
        // Archived, and blank or noisy by turns, as a held copy could stand.
        let done: HashSet<String> = ["9".to_owned()].into();
        let noise = NoiseFilter::new(&["ack"], &[]);
        root.message.content = "  ".to_owned();
        let blank = flags(&root, &done, &noise, &classification);
        root.message.content = "ack".to_owned();
        let noisy = flags(&root, &done, &noise, &classification);
        assert_eq!((blank | noisy) & (FLAG_DONE | FLAG_NOISE | FLAG_BLANK), 0);
        assert_eq!(blank & FLAG_SYSTEM, FLAG_SYSTEM, "bit 9 on a system row");
        assert_eq!(noisy & FLAG_SYSTEM, FLAG_SYSTEM);
        assert!(
            blank <= FLAGS_IN_USE && noisy <= FLAGS_IN_USE,
            "no bit above the contract's cap"
        );
    }
}
