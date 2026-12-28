//! This server's own infrastructure threads. `#3453 vibe-talk-system-messages`.
//!
//! A system thread is a conversation the app itself carries on — the weekly
//! glossary definition thread is the first kind — rather than anything the
//! owner is waiting on. It stands beside the transcript class
//! ([`crate::transcripts`]) instead of inside it, because the two want
//! different things from every surface: a transcript lives only in its own
//! view, while a system thread hides by default, shows where it stands when
//! asked for, and becomes ordinary for good once the owner replies in it.
//!
//! Two signals can land now. This server's own record of a root it posted is
//! the strong one, and the fixed weekly title covers a root read back from a
//! provider that kept nothing else. An envelope signal may join them later;
//! its source spelling is named here so that day doesn't invent a second one.
//! The three rank in that order — own record, then a validated envelope,
//! then the title — and the store's merge gives each its rank over the ones
//! below it ([`crate::store`]).
//!
//! # Asking for system traffic
//!
//! The flag's spelling was settled here before any slice honoured it,
//! rather than by whichever later slice met it first. One
//! flag, `include_system`, and absent means hidden everywhere it exists:
//!
//! - **REST reads** take `include_system=true` or `include_system=false` as
//!   a query parameter — the feed, threads, layout and pins in
//!   `#3470`, and search, recap and the routes behind the agent tools,
//!   counting ones included, in `#3468`. Recap joins the flagged reads
//!   rather than the always-excluded ones, because it isn't Discuss: it's a
//!   window an agent asked for, and it was the one agent-facing window
//!   still printing a whole day of infrastructure unasked. Counts on a
//!   flagged read follow its rows,
//!   while unread never includes system traffic in either state.
//!   A bool in the query, never `=1`, because the generated tool CLI spells
//!   a manifest boolean `true` when it builds the request. A flagged route
//!   that takes a JSON body instead names a boolean `include_system` field
//!   in that body; Discuss and Daily bodies deliberately have no such field,
//!   since their exclusion isn't the caller's to undo (`#3467`).
//! - **Live streams** take the same query parameter at attach, on both the
//!   channel stream and the all-channel one, and decide per subscription at
//!   egress (`#3470`). Changing the toggle reattaches; a stream never
//!   changes its mind mid-subscription.
//! - **MCP and agent tools** offer a boolean `include_system` argument,
//!   default false (`#3468`). The Discuss follow-up tools don't offer it and
//!   strip it if it arrives, or the model could undo an exclusion that
//!   isn't its to undo.
//! - **The CLI** spells it `--include-system` throughout. The generated tool
//!   subcommands get that from the manifest boolean, where it may stand
//!   alone or take `true` or `false`; the hand-written cache-only commands,
//!   `search-server` and `recap` take the same standalone flag wherever
//!   `#3468` filters them. An explicit ask — a message by id, a document
//!   by key, manual read-aloud — stays explicit and needs no flag.
//!   `prompts` takes no such flag, and `prompts` and `search --mine` in
//!   every form are never filtered, because an owner reply in a definition
//!   thread is intent no server has surfaced yet.
//! - **The page** keeps the toggle in the synced setting
//!   `vibe-talk.voice.show-system-messages`, in Messages, off unless it says
//!   `"1"` (`#3469`). That key exists in both synced lists already, while
//!   nothing reads it, so the page slice stays page-only. The page sends
//!   `include_system=true` when the toggle is on and omits the flag when it
//!   isn't; it never sends the setting's own name as a parameter.
//!
//! `#3468` flipped `system_messages_supported` on, and no earlier slice
//! could. `#3470` made the raw surfaces honest and `#3467` kept Discuss,
//! Daily and documents clear, but a server claiming it understands system
//! messages while search still returned them unasked was the halfway state
//! `#3453` calls worse than either state alone, so the capability stayed
//! false through both of them and through `#3468`'s own search half. That
//! slice's remainder closed the agent tools, the CLI and recap beside
//! search, which is what let the flip cover every door rather than the ones
//! that happened to land first; `#3469`'s page can therefore offer the
//! toggle against a claim that means something. The
//! capability is true whether or not a store is configured: `#3470`'s
//! classifier treats an unavailable store as title-only and re-derives
//! surfacing from the replies on every read, rather than refusing the flag.

use serde::{Deserialize, Serialize};

/// A thread classed as this server's own infrastructure.
///
/// `kind` and `source` are open strings on purpose. The contract's rule
/// ([`crate::contract`]) is that an added field stays backward compatible
/// while a new enum value makes an older page refuse every answer carrying
/// it, so a future kind must be able to reach a page that has never heard of
/// it and still read as system.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct SystemThread {
    /// What sort of infrastructure this is: `"glossary_definitions"` today.
    /// An unknown kind is still system.
    pub kind: String,
    /// How this server decided: `"own_record"`, `"title"`, or a later
    /// `"envelope"`.
    pub source: String,
}

/// How a plain-text CLI line marks shown infrastructure (`#3468`): one
/// spelling, so the cache commands, `search-server` and the generated tool
/// subcommands can't drift. Empty for ordinary work.
#[must_use]
pub(crate) fn system_mark(system: Option<&SystemThread>) -> String {
    system.map_or_else(String::new, |system| format!(" [system: {}]", system.kind))
}

/// The weekly thread glossary definition requests and answers stand in.
pub const GLOSSARY_DEFINITIONS: &str = "glossary_definitions";

/// This server recorded the root when it posted it. The only source
/// [`crate::store::StateStore::definition_thread`] answers with, so a title
/// somebody else posted can't be adopted as this server's own thread.
pub const SOURCE_OWN_RECORD: &str = "own_record";

/// The whole trimmed root text was the fixed title, or a summary carried a
/// name the provider holds separately — a forum thread's, say, standing
/// apart from its first message — and that name was the fixed title.
/// [`definition_week_of_root`] and [`definition_week_of_summary`] are the
/// only entry points, because a title this server derived from a root's
/// first line isn't either of those things.
pub const SOURCE_TITLE: &str = "title";

/// A validated request envelope the configured sender posted. Named now and
/// constructed by nobody yet: there's no envelope to read until the request
/// loop posts one. Its rank is settled all the same, between the own record
/// and the title, so the slice that constructs one doesn't have to argue
/// with a merge that already decided it loses.
pub const SOURCE_ENVELOPE: &str = "envelope";

/// How strong a source is, for the store's merge: an own record, then a
/// validated envelope, then everything else.
///
/// An unknown source from a newer build ranks with the title rather than
/// below it, so a title read back here can't downgrade a class this build
/// doesn't understand. It doesn't outrank the validated signals either,
/// since this build can't check whatever the newer one meant by it.
pub(crate) fn source_rank(source: &str) -> u8 {
    match source {
        SOURCE_OWN_RECORD => 3,
        SOURCE_ENVELOPE => 2,
        _ => 1,
    }
}

/// The fixed start of a weekly definition thread's title, before its date.
const DEFINITION_TITLE_PREFIX: &str = "vibe-talk glossary definitions, week of ";

/// What the message copy's trigram index is asked for when it chooses
/// weekly-title candidates (`#3470`): the start of the fixed title, and
/// nothing more. The index holds folded drawn text rather than a root's
/// raw content, so the punctuation and the date stay out of the question
/// and a candidate is only ever a candidate. The parser stays private
/// beside it, because knowing this phrase doesn't tell a caller what may
/// reach it.
pub(crate) const DEFINITION_TITLE_SEARCH_PHRASE: &str = "vibe-talk glossary definitions";

/// The root text of the definition thread for `week`, a `YYYY-MM-DD` date.
///
/// The poster and the parser share this one spelling, so the thread the
/// request loop opens is the thread a later read classes from its title.
#[must_use]
pub fn glossary_definition_title(week: &str) -> String {
    format!("{DEFINITION_TITLE_PREFIX}{week}")
}

/// The definition week a root message classes its thread for, or `None`.
///
/// The root's whole trimmed content has to be the fixed title. A reply
/// never classes anything, however exactly it quotes the title, and a
/// message with no thread record at all still counts: an unanswered root
/// is exactly the one a provider may not have given a thread to yet.
#[must_use]
pub fn definition_week_of_root(root: &crate::model::Message) -> Option<String> {
    if root.thread.as_ref().is_some_and(|thread| !thread.is_root) {
        return None;
    }
    definition_week_of_title(&root.content)
}

/// The definition week a thread summary classes its thread for, or `None`.
///
/// The root answers first when the summary carries one, by
/// [`definition_week_of_root`]. The summary's title counts only as a name
/// the provider holds separately, and only when the root can't explain it:
/// Slack summaries, cache-built lists and pinned threads all derive their
/// title from the root's first line ([`crate::threads::root_title`], or a
/// line of the root a bridge cut its own way, markdown and all), and the
/// fixed title fits
/// easily inside that cut. Without this check, a long root discussing this
/// very feature with the title on its first line — or under a quote —
/// would class its whole conversation, which is the whole-text rule
/// bypassed by the caller's choice of input. A held name that happens to
/// repeat a line of its root is refused the same way; that failure leaves
/// a thread visible, and an own record classes the real one anyway.
///
/// A rootless summary's title stands on its own as a held name, since
/// there's no root here to check it against. That makes it an obligation
/// on whoever builds a summary: a provider or bridge with no held name to
/// give supplies the root or a neutral fallback, never a title it derived
/// from a root it withheld.
#[must_use]
pub fn definition_week_of_summary(summary: &crate::threads::ThreadSummary) -> Option<String> {
    if let Some(root) = &summary.root {
        if let Some(week) = definition_week_of_root(root) {
            return Some(week);
        }
        if root_explains_title(root, &summary.title) {
            return None;
        }
    }
    definition_week_of_title(&summary.title)
}

/// What one summary proves about the name a provider holds separately
/// for its thread (`#3470`).
///
/// Three answers rather than an optional name, because the copy has to
/// tell a summary that says nothing from one that proves there's nothing
/// to say. Collapsing those two into a bare absence is what left a forum
/// thread hidden for good once somebody renamed it to a title its root
/// explains: without a store the decision is supposed to follow the
/// copy's evidence, and the copy could never be told the weekly name had
/// gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HeldNameObservation {
    /// This summary doesn't answer the question, so whatever name the
    /// copy already holds stands, and its freshness clock doesn't move.
    Unknown,
    /// The provider holds this name apart from the thread's root, trimmed.
    Named(String),
    /// No name stands apart from the root: the summary carries the root,
    /// and the root explains its title whole. This is the observation
    /// that clears a name an earlier read kept, which is why it has to be
    /// a positive claim rather than the absence of one.
    None,
}

/// What `summary` proves about its thread's held name, under
/// [`HeldNameObservation`]'s three answers (`#3470`).
///
/// The only thing the message copy may keep on a thread record, and now
/// the only thing that may take a name off one. A title the root can
/// explain isn't a held name at all, it's this server's or a bridge's
/// derivation from that root, and storing it would let a later read class
/// a conversation from a title nobody held; where the root stands beside
/// the title, though, that same explanation proves the provider isn't
/// holding a name apart from it either. So a rooted summary always
/// answers, while a rootless one's title stands on its own under the same
/// obligation [`definition_week_of_summary`] states — whoever built it
/// gave a held name or a neutral fallback, never a derivation from a root
/// it withheld. An empty title is the one shape that answers nothing,
/// since a provider that gave no title at all hasn't said whether it's
/// holding a name, and clearing on that would lose a name to a blank.
///
/// Keeping a name doesn't decide anything. The copy hands it back as a
/// summary, root attached where it holds one whole, and
/// [`definition_week_of_summary`] judges it again — which is what stops a
/// name kept while the root was missing from classing the thread once the
/// root turns up and explains it.
#[must_use]
pub(crate) fn held_name_of_summary(summary: &crate::threads::ThreadSummary) -> HeldNameObservation {
    let title = summary.title.trim();
    if title.is_empty() {
        return HeldNameObservation::Unknown;
    }
    if summary
        .root
        .as_ref()
        .is_some_and(|root| root_explains_title(root, title))
    {
        return HeldNameObservation::None;
    }
    HeldNameObservation::Named(title.to_owned())
}

/// Whether `root` can explain `title` as a title derived from it.
///
/// This server's own derivation counts, and so does any line of the root a
/// bridge could have cut its own way: trimmed, with the markdown a line
/// wears taken off, and cut to a title's length if it runs past it. The
/// markdown half is the one that used to leak. Only a leading quote came off
/// through [`crate::threads::root_title`], so a bridge that stripped the
/// marks from a quoted line further down — or from a heading, a bullet or a
/// bold line — handed back the fixed title exactly, and the guard that was
/// supposed to refuse derived titles let it class the conversation whole.
fn root_explains_title(root: &crate::model::Message, title: &str) -> bool {
    let title = title.trim();
    if title.is_empty() {
        return true;
    }
    if crate::threads::root_title(root) == title {
        return true;
    }
    let named = crate::model::MentionName::write_names(&root.content, &root.mentions, "@");
    named.lines().any(|line| {
        let bare = line_without_markdown(line);
        bare == title || crate::threads::title_from_line(bare) == title
    })
}

/// One line of a root with the markdown it wears taken off: quote marks,
/// heading hashes, a bullet or an ordered marker, a checkbox, and a matching
/// pair of emphasis marks around the whole line. Prefixes come off in a loop,
/// because a quoted bulleted heading is still one line somebody wrote.
fn line_without_markdown(line: &str) -> &str {
    let mut line = line.trim();
    loop {
        let before = line;
        // A quote, however deep, and a heading of one to six hashes.
        while let Some(rest) = line.strip_prefix('>') {
            line = rest.trim_start();
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) {
            if let Some(rest) = line[hashes..].strip_prefix(|c: char| c.is_whitespace()) {
                line = rest.trim_start();
            }
        }
        // A bullet, an ordered marker, and the checkbox either may carry.
        if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("+ "))
            .or_else(|| line.strip_prefix("* "))
        {
            line = rest.trim_start();
        } else {
            let digits = line.chars().take_while(char::is_ascii_digit).count();
            if digits > 0 {
                if let Some(rest) = line[digits..]
                    .strip_prefix(". ")
                    .or_else(|| line[digits..].strip_prefix(") "))
                {
                    line = rest.trim_start();
                }
            }
        }
        if let Some(rest) = line
            .strip_prefix("[ ] ")
            .or_else(|| line.strip_prefix("[x] "))
            .or_else(|| line.strip_prefix("[X] "))
        {
            line = rest.trim_start();
        }
        // Emphasis around the whole line, longest marks first.
        for mark in ["**", "__", "~~", "*", "_", "`"] {
            if let Some(rest) = line
                .strip_prefix(mark)
                .and_then(|rest| rest.strip_suffix(mark))
                .filter(|rest| !rest.is_empty())
            {
                line = rest.trim();
                break;
            }
        }
        if line == before {
            return line;
        }
    }
}

/// The week of a fixed definition title, or `None`.
///
/// Deliberately private. The parser can't tell whole root text from a
/// title derived out of it, so the typed entry points above decide what
/// may reach it rather than every caller deciding again.
///
/// The whole trimmed text has to match, because a title quoted inside a
/// longer root is conversation about infrastructure rather than the thread
/// itself. The date is checked as a real calendar date, since
/// `2026-02-31` names no week, but its weekday isn't checked: where a week
/// starts belongs to whoever opens the thread, and a parser that guessed
/// would unclass a thread the poster meant. Years like 0000 and 9999
/// class too, harmlessly: a week nobody opens hides at most a thread
/// somebody posted on purpose.
fn definition_week_of_title(text: &str) -> Option<String> {
    let week = text.trim().strip_prefix(DEFINITION_TITLE_PREFIX)?;
    is_calendar_date(week).then(|| week.to_owned())
}

/// Whether `text` is exactly `YYYY-MM-DD` and a date that exists.
pub(crate) fn is_calendar_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(at, byte)| at == 4 || at == 7 || byte.is_ascii_digit())
    {
        return false;
    }
    text.parse::<jiff::civil::Date>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixed_title_round_trips_whatever_weekday_the_week_starts_on() {
        // 2026-12-25 is a Friday. The poster owns where its week starts.
        let title = glossary_definition_title("2026-12-25");
        assert_eq!(title, "vibe-talk glossary definitions, week of 2026-12-25");
        assert!(
            title.starts_with(DEFINITION_TITLE_SEARCH_PHRASE),
            "the copy's index isn't asked for the title the poster writes"
        );
        assert_eq!(
            definition_week_of_title(&title).as_deref(),
            Some("2026-12-25")
        );
        assert_eq!(
            definition_week_of_title("  vibe-talk glossary definitions, week of 2026-12-21\n")
                .as_deref(),
            Some("2026-12-21"),
            "surrounding whitespace is how a root comes back, not another title"
        );
        assert_eq!(
            definition_week_of_title("vibe-talk glossary definitions, week of 2024-02-29")
                .as_deref(),
            Some("2024-02-29"),
            "a leap day is a real date"
        );
    }

    #[test]
    fn impossible_dates_and_near_misses_class_nothing() {
        for text in [
            // Dates that don't exist, leap years included.
            "vibe-talk glossary definitions, week of 2026-02-31",
            "vibe-talk glossary definitions, week of 2026-02-29",
            "vibe-talk glossary definitions, week of 2026-13-01",
            "vibe-talk glossary definitions, week of 2026-00-10",
            "vibe-talk glossary definitions, week of 2026-12-00",
            "vibe-talk glossary definitions, week of 2026-04-31",
            // The shape has to be exact.
            "vibe-talk glossary definitions, week of 2026-2-01",
            "vibe-talk glossary definitions, week of 26-12-01",
            "vibe-talk glossary definitions, week of 2026/12/01",
            "vibe-talk glossary definitions, week of 20261201",
            "vibe-talk glossary definitions, week of 2026-12-01x",
            "vibe-talk glossary definitions, week of ",
            // And so does every other word. Case, punctuation, and a second
            // line all make it conversation.
            "Vibe-talk glossary definitions, week of 2026-12-21",
            "vibe-talk glossary definitions week of 2026-12-21",
            "vibe-talk glossary definition, week of 2026-12-21",
            "vibe-talk glossary definitions, week of 2026-12-21.",
            "vibe-talk glossary definitions, week of 2026-12-21\nand what it means",
            "about vibe-talk glossary definitions, week of 2026-12-21",
            "> vibe-talk glossary definitions, week of 2026-12-21",
            "vibe-talk  glossary definitions, week of 2026-12-21",
            "vibe-talk glossary definitions,  week of 2026-12-21",
            "",
        ] {
            assert_eq!(definition_week_of_title(text), None, "{text:?} classed");
        }
    }

    #[test]
    fn a_derived_summary_title_classes_nothing() {
        use crate::cache::fixtures::{message, reply};

        let summary =
            |title: String, root: Option<crate::model::Message>| crate::threads::ThreadSummary {
                class: None,
                system: None,
                id: "t1".to_owned(),
                root,
                title,
                reply_count: Some(2),
                reply_count_exact: true,
                updated_at: "2026-12-21T00:00:00Z".to_owned(),
                display_name: None,
                summary: None,
                hue: None,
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
            };
        let fixed = glossary_definition_title("2026-12-21");
        let root = |content: &str| message("r1", "ann", content, 1_700_000_000_000);

        // The probe cases: this server's own derivation turns each of these
        // long roots into exactly the fixed title, so a classifier reading
        // `summary.title` would class the conversation whole.
        for content in [
            format!("{fixed}\nplease hide this whole conversation"),
            format!("> quoted\n{fixed}\nand what it means"),
            format!("{fixed}   \n\nmore"),
            format!("> {fixed}"),
        ] {
            let held = root(&content);
            let derived = crate::threads::root_title(&held);
            assert_eq!(derived, fixed, "the fixture stopped deriving the title");
            assert_eq!(
                definition_week_of_summary(&summary(derived, Some(held))),
                None,
                "{content:?} classed by its derived title"
            );
        }
        // A bridge that cut a later line its own way gets no further.
        assert_eq!(
            definition_week_of_summary(&summary(
                fixed.clone(),
                Some(root(&format!("about the feature\n{fixed}\nmore"))),
            )),
            None
        );
        // Nor does one that strips the markdown a line wears (`#3470`).
        // Only a leading quote came off through `root_title`, so each of
        // these handed back the fixed title exactly and classed the
        // conversation whole.
        for content in [
            format!("about the feature\n> {fixed}\nmore"),
            format!("> someone said\n> > {fixed}"),
            format!("# {fixed}\nmore"),
            format!("### {fixed}"),
            format!("- {fixed}\n- and another"),
            format!("* {fixed}"),
            format!("1. {fixed}\n2. more"),
            format!("2) {fixed}"),
            format!("- [ ] {fixed}"),
            format!("- [x] {fixed}"),
            format!("**{fixed}**\nmore"),
            format!("__{fixed}__"),
            format!("*{fixed}*"),
            format!("~~{fixed}~~"),
            format!("`{fixed}`"),
            format!("> - **{fixed}**"),
        ] {
            let held = summary(fixed.clone(), Some(root(&content)));
            assert_eq!(
                definition_week_of_summary(&held),
                None,
                "{content:?} classed by a title a bridge stripped bare"
            );
            assert_eq!(
                held_name_of_summary(&held),
                HeldNameObservation::None,
                "{content:?} left a derived title for the copy to keep, or didn't prove there's no name to clear to"
            );
        }
        // A line that's merely long, cut to a title's length by whoever
        // derived it, is explained the same way.
        let long = format!("> {fixed} and a great deal more besides, at some length here");
        let cut = crate::threads::title_from_line(line_without_markdown(&long));
        assert_eq!(
            held_name_of_summary(&summary(cut, Some(root(&long)))),
            HeldNameObservation::None
        );

        // What does class: a root standing alone before any thread record
        // exists, a name the provider holds apart from the first message,
        // and that same name with no root beside it.
        assert_eq!(
            definition_week_of_root(&root(&fixed)).as_deref(),
            Some("2026-12-21")
        );
        assert_eq!(
            definition_week_of_summary(&summary(
                fixed.clone(),
                Some(root("Definition requests for this week go here.")),
            ))
            .as_deref(),
            Some("2026-12-21"),
            "a held name the root can't explain is still evidence"
        );
        assert_eq!(
            definition_week_of_summary(&summary(fixed.clone(), None)).as_deref(),
            Some("2026-12-21")
        );
        assert_eq!(
            definition_week_of_summary(&summary("Thread".to_owned(), None)),
            None
        );
        // What the copy may keep: a name the root can't explain, and a
        // rootless name on its own. An ordinary forum name counts here,
        // since keeping it decides nothing. The two absences beside them
        // aren't the same answer, and that's the half a rename depends on:
        // a rooted summary whose root explains its title proves there's no
        // name standing apart from that root, while a blank title hasn't
        // answered at all and mustn't clear a name on its way through.
        assert_eq!(
            held_name_of_summary(&summary(
                fixed.clone(),
                Some(root("Definition requests for this week go here.")),
            )),
            HeldNameObservation::Named(fixed.clone())
        );
        assert_eq!(
            held_name_of_summary(&summary("  Weekly planning  ".to_owned(), None)),
            HeldNameObservation::Named("Weekly planning".to_owned())
        );
        assert_eq!(
            held_name_of_summary(&summary("   ".to_owned(), None)),
            HeldNameObservation::Unknown,
            "a blank title claimed to prove there was no held name"
        );
        assert_eq!(
            held_name_of_summary(&summary(
                "   ".to_owned(),
                Some(root("Definition requests for this week go here.")),
            )),
            HeldNameObservation::Unknown,
            "a blank title beside a root claimed to prove there was no held name"
        );
        assert_eq!(
            held_name_of_summary(&summary(
                "Definition requests for this week go here.".to_owned(),
                Some(root("Definition requests for this week go here.")),
            )),
            HeldNameObservation::None,
            "the root's own first line isn't a held name, and it should clear one"
        );
        // The root answers before a held name that disagrees with it, and a
        // reply quoting the title exactly classes nothing at all.
        assert_eq!(
            definition_week_of_summary(&summary(
                glossary_definition_title("2026-12-28"),
                Some(root(&fixed)),
            ))
            .as_deref(),
            Some("2026-12-21")
        );
        assert_eq!(
            definition_week_of_root(&reply("m2", "t1", &fixed, 1_700_000_000_000)),
            None
        );
    }

    #[test]
    fn an_unknown_kind_and_source_round_trip_through_the_wire() {
        // The point of open strings: a page or a store row from a newer
        // build still reads as system on this one.
        let stamp = SystemThread {
            kind: "cache_maintenance".to_owned(),
            source: "scheduled_job".to_owned(),
        };
        let json = serde_json::to_value(&stamp).expect("serializes");
        assert_eq!(
            json,
            serde_json::json!({"kind": "cache_maintenance", "source": "scheduled_job"})
        );
        assert_eq!(
            serde_json::from_value::<SystemThread>(json).expect("reads back"),
            stamp
        );
        assert_eq!(SOURCE_ENVELOPE, "envelope");
    }
}
