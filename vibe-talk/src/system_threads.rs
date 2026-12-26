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

/// The weekly thread glossary definition requests and answers stand in.
pub const GLOSSARY_DEFINITIONS: &str = "glossary_definitions";

/// This server recorded the root when it posted it. The only source
/// [`crate::store::StateStore::definition_thread`] answers with, so a title
/// somebody else posted can't be adopted as this server's own thread.
pub const SOURCE_OWN_RECORD: &str = "own_record";

/// The whole trimmed root text was the fixed title, or a summary's whole
/// title was and isn't the one this server derives from its root — a name
/// the provider holds separately, as a forum thread's stands apart from
/// its first message.
pub const SOURCE_TITLE: &str = "title";

/// A validated request envelope the configured sender posted. Named now and
/// constructed by nobody yet: there's no envelope to read until the request
/// loop posts one.
pub const SOURCE_ENVELOPE: &str = "envelope";

/// The fixed start of a weekly definition thread's title, before its date.
const DEFINITION_TITLE_PREFIX: &str = "vibe-talk glossary definitions, week of ";

/// The root text of the definition thread for `week`, a `YYYY-MM-DD` date.
///
/// The poster and the parser share this one spelling, so the thread the
/// request loop opens is the thread a later read classes from its title.
#[must_use]
pub fn glossary_definition_title(week: &str) -> String {
    format!("{DEFINITION_TITLE_PREFIX}{week}")
}

/// The week of a fixed definition title, or `None`.
///
/// The whole trimmed text has to match, because a title quoted inside a
/// longer root is conversation about infrastructure rather than the thread
/// itself. The date is checked as a real calendar date, since
/// `2026-02-31` names no week, but its weekday isn't checked: where a week
/// starts belongs to whoever opens the thread, and a parser that guessed
/// would unclass a thread the poster meant.
#[must_use]
pub fn definition_week_of_title(text: &str) -> Option<String> {
    let week = text.trim().strip_prefix(DEFINITION_TITLE_PREFIX)?;
    is_calendar_date(week).then(|| week.to_owned())
}

/// Whether `text` is exactly `YYYY-MM-DD` and a date that exists.
fn is_calendar_date(text: &str) -> bool {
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
