//! The one-time orientation for a fresh conversation (owner 358).
//!
//! Every fresh conversation gets this text once, and `agentctl
//! orientation` prints it again on request. One renderer serves both,
//! so the injected text and the command can't drift apart, and the
//! Python edition renders the same bytes for the same inputs (the
//! cross differential pins the literal). Resumed conversations,
//! ordinary sends, batches, and chat requests never repeat it.

use std::path::Path;

use crate::profiles::{setting_value, SettingValue};

/// The `settings.json` key that sets the verdict words a registry
/// teaches and watches for: 1 to 16 markers, each 1 to 64 bytes
/// (see [`validate_markers`]). With exactly two, the order is
/// finished, then blocked. Absent or unusable is the `DONE:` /
/// `BLOCKED:` default.
pub(crate) const DONE_MARKERS_KEY: &str = "done_markers";

/// Most verdict words a registry may set.
pub(crate) const MAX_MARKERS: usize = 16;
/// Most bytes one verdict word may hold. Sixteen of these keep the
/// rendered orientation near a kilobyte, clear of both the typed
/// prompt limit and the turnover journal bound.
pub(crate) const MAX_MARKER_BYTES: usize = 64;

/// The verdict words when the registry doesn't set its own.
pub(crate) fn default_markers() -> Vec<String> {
    vec!["DONE:".to_owned(), "BLOCKED:".to_owned()]
}

/// Unicode's `Default_Ignorable_Code_Point` set, plus the
/// interlinear-annotation format characters U+FFF9-U+FFFB that
/// Unicode leaves out of it, spelled out because neither edition's
/// standard library exposes the property and the rule has to mean
/// the same bytes in both. A screen may render these away entirely,
/// so a marker holding one would be taught in one shape and
/// listened for in another.
fn rendered_away(character: char) -> bool {
    matches!(
        character,
        '\u{ad}' | '\u{34f}' | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// Why `markers` can't be verdict words, when it can't. The rule
/// mirrors what the parsers strip, because a marker they strip away
/// can never match: interactive verdicts strip leading whitespace
/// and one reply bullet, the headless one also `*`, `_` and `#`, and
/// the queue's text rule rewrites the taught text while a watcher
/// would keep the raw bytes — it escapes control and direction
/// characters, and it types U+2028 and U+2029 as a line feed, so an
/// interior separator would teach one word across two lines.
/// Default-ignorable and interlinear-annotation characters go
/// the same way, since a screen may render them away. So: 1 to 16
/// markers, no duplicates, each 1 to 64 bytes with no leading or
/// trailing whitespace, no control, direction, line-separator,
/// default-ignorable or interlinear-annotation character anywhere
/// (tabs and newlines included), and a first character that isn't
/// whitespace, `*`, `_`, `#` or a reply bullet. A marker
/// that's a prefix of another still matches, so it isn't refused.
/// The Python edition holds the same rule, and the pinned
/// `--done-marker` flag takes it too, as a usage error rather than a
/// fallback.
pub(crate) fn validate_markers(markers: &[String]) -> Result<(), String> {
    if markers.is_empty() || markers.len() > MAX_MARKERS {
        return Err(format!(
            "it must hold 1 to {MAX_MARKERS} markers, got {}",
            markers.len()
        ));
    }
    for (index, marker) in markers.iter().enumerate() {
        let at = format!("marker {}", index + 1);
        if marker.is_empty() || marker.len() > MAX_MARKER_BYTES {
            return Err(format!(
                "{at} must be 1 to {MAX_MARKER_BYTES} bytes, got {}",
                marker.len()
            ));
        }
        if markers[..index].contains(marker) {
            return Err(format!("{at} duplicates an earlier marker"));
        }
        if marker.trim() != marker {
            return Err(format!("{at} has leading or trailing whitespace"));
        }
        if marker.chars().any(|character| {
            character.is_control()
                || agent_queue::text::is_direction_control(character)
                || matches!(character, '\u{2028}' | '\u{2029}')
                || rendered_away(character)
        }) {
            return Err(format!(
                "{at} holds a control, direction, line-separator, \
                 default-ignorable or interlinear-annotation character"
            ));
        }
        // The whitespace test is redundant after the trim test above;
        // it stays so this list reads as the whole first-character
        // rule in one place.
        if marker.chars().next().is_some_and(|first| {
            first.is_whitespace() || matches!(first, '*' | '_' | '#' | '◆' | '●' | '⏺' | '•')
        }) {
            return Err(format!(
                "{at} starts with whitespace, *, _, # or a reply bullet, \
                 which the verdict parsers strip"
            ));
        }
    }
    Ok(())
}

/// The registry's verdict words from `settings.json`, with a warning
/// for the caller to print when a present value can't be used. A
/// missing file or key, and a damaged file too, is the default
/// without comment — damaged-file silence is what keeps the editions
/// identical, since the Python reader can't tell damaged from
/// absent — because a damaged settings file must never stop a start
/// or a help command. A present-but-unusable value (not a list of
/// strings [`validate_markers`] accepts) is the default whole, with
/// the warning naming why: teaching words nothing listens for must
/// never fail silently.
pub(crate) fn markers(registry: &Path) -> (Vec<String>, Option<String>) {
    let SettingValue::Value(value) = setting_value(registry, DONE_MARKERS_KEY) else {
        return (default_markers(), None);
    };
    let unusable = |problem: String| {
        (
            default_markers(),
            Some(format!(
                "{DONE_MARKERS_KEY} in {} is unusable: {problem}; \
                 using DONE: and BLOCKED:",
                registry.join(crate::profiles::SETTINGS_FILE).display()
            )),
        )
    };
    let Some(items) = value.as_array() else {
        return unusable("it must be a list of strings".to_owned());
    };
    let Some(markers) = items
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()
    else {
        return unusable("it must be a list of strings".to_owned());
    };
    match validate_markers(&markers) {
        Ok(()) => (markers, None),
        Err(problem) => unusable(problem),
    }
}

/// The orientation for `name`, who answers to `manager`, with the
/// registry's `markers`. Either name may be unknown; a cloud agent
/// gets the paragraph that admits no watcher reads its verdict.
/// Paragraphs joined by blank lines, no trailing newline.
pub(crate) fn render(
    name: Option<&str>,
    manager: Option<&str>,
    markers: &[String],
    cloud: bool,
) -> String {
    let opening = match (name, manager) {
        (Some(name), Some(manager)) => {
            format!("You are {name}, and you answer to {manager} through agentctl.")
        }
        (Some(name), None) => format!("You are {name}, an agent managed through agentctl."),
        (None, Some(manager)) => {
            format!("You are an agent who answers to {manager} through agentctl.")
        }
        (None, None) => "You are an agent managed through agentctl.".to_owned(),
    };
    let verdict = if markers.len() == 2 {
        let (finished, blocked) = (&markers[0], &markers[1]);
        format!(
            "When you stop working on an assignment, open your reply with one of two words. \
             {finished} means the work is finished and someone can check it. {blocked} means \
             you can't go further, including when you're waiting on a test run, a review or a \
             decision; say what you're waiting on in the same line. Don't write {finished} for \
             work that's merely paused, and don't invent other state words. Progress notes \
             while you're still working need no such line."
        )
    } else {
        format!(
            "When you stop working on an assignment, open your reply with one of these exact \
             prefixes: {}. When you're waiting on a test run, a review or a decision, say what \
             you're waiting on in the same line, and don't use a finished word for work that's \
             merely paused. Don't invent other state words. Progress notes while you're still \
             working need no such line.",
            markers.join(", ")
        )
    };
    let messaging = if cloud {
        let recipient = match manager {
            Some(manager) => format!("messages to {manager}"),
            None => "messages to your manager".to_owned(),
        };
        format!(
            "No watcher reads a cloud agent's verdict, so your reply is what a person reads. \
             Put the verdict word and the whole report in that reply, and don't assume anyone \
             is notified until they look. Message other agents with agentctl send where it's \
             available, never by typing into their terminal; {recipient} use --queue-only \
             unless you need proof of delivery in this turn. A successful send means the \
             message arrived, not that anyone acted on it; agentctl adv delivery receipt NAME \
             ID says where a message ended."
        )
    } else {
        let recipient = match manager {
            Some(manager) => format!("Messages to {manager}"),
            None => "Messages to your manager".to_owned(),
        };
        format!(
            "Message other agents with agentctl send, never by typing into their terminal. \
             {recipient} use --queue-only unless you need proof of delivery in this turn. \
             Where watch-agents runs, send no completion message: your verdict, reply, and \
             handoff are the report, with the idle episode as backstop. Still send for a \
             question, or when no watcher runs. A successful send means the message arrived, \
             not that anyone acted on it; agentctl adv delivery receipt NAME ID says where a \
             message ended."
        )
    };
    [
        opening,
        verdict,
        messaging,
        "Run agentctl orientation to read this again.".to_owned(),
    ]
    .join("\n\n")
}

/// The orientation above a brief, the brief verbatim below it.
pub(crate) fn with_brief(orientation: &str, brief: &str) -> String {
    format!("{orientation}\n\n{brief}")
}

/// Whether a brief must travel bare, with the orientation following
/// as its own message: a single-line slash command (a `/goal` brief
/// included) that the harness acts on only while it stands alone.
pub(crate) fn slash_brief(brief: &str) -> bool {
    crate::sender_header::is_slash_command(brief.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The literals below are the contract: the Python edition and the
    // cross differential pin the same bytes, so they're written out
    // whole rather than assembled from the renderer's own pieces.

    #[test]
    fn the_default_named_orientation_is_exact() {
        assert_eq!(
            render(
                Some("worker"),
                Some("coordinator"),
                &default_markers(),
                false
            ),
            "You are worker, and you answer to coordinator through agentctl.\n\n\
             When you stop working on an assignment, open your reply with one of two words. \
             DONE: means the work is finished and someone can check it. BLOCKED: means you \
             can't go further, including when you're waiting on a test run, a review or a \
             decision; say what you're waiting on in the same line. Don't write DONE: for work \
             that's merely paused, and don't invent other state words. Progress notes while \
             you're still working need no such line.\n\n\
             Message other agents with agentctl send, never by typing into their terminal. \
             Messages to coordinator use --queue-only unless you need proof of delivery in \
             this turn. Where watch-agents runs, send no completion message: your verdict, \
             reply, and handoff are the report, with the idle episode as backstop. Still send \
             for a question, or when no watcher runs. A successful send means the message \
             arrived, not that anyone acted on it; agentctl adv delivery receipt NAME ID says \
             where a message ended.\n\n\
             Run agentctl orientation to read this again."
        );
    }

    #[test]
    fn the_blank_orientation_is_exact() {
        assert_eq!(
            render(None, None, &default_markers(), false),
            "You are an agent managed through agentctl.\n\n\
             When you stop working on an assignment, open your reply with one of two words. \
             DONE: means the work is finished and someone can check it. BLOCKED: means you \
             can't go further, including when you're waiting on a test run, a review or a \
             decision; say what you're waiting on in the same line. Don't write DONE: for work \
             that's merely paused, and don't invent other state words. Progress notes while \
             you're still working need no such line.\n\n\
             Message other agents with agentctl send, never by typing into their terminal. \
             Messages to your manager use --queue-only unless you need proof of delivery in \
             this turn. Where watch-agents runs, send no completion message: your verdict, \
             reply, and handoff are the report, with the idle episode as backstop. Still send \
             for a question, or when no watcher runs. A successful send means the message \
             arrived, not that anyone acted on it; agentctl adv delivery receipt NAME ID says \
             where a message ended.\n\n\
             Run agentctl orientation to read this again."
        );
        // One name without the other.
        assert!(render(Some("worker"), None, &default_markers(), false)
            .starts_with("You are worker, an agent managed through agentctl.\n\n"));
        assert!(render(None, Some("lead"), &default_markers(), false)
            .starts_with("You are an agent who answers to lead through agentctl.\n\n"));
    }

    #[test]
    fn custom_markers_keep_the_template_for_two_and_list_the_rest() {
        let two = vec!["FINISHED:".to_owned(), "STUCK:".to_owned()];
        assert_eq!(
            render(Some("w"), None, &two, false)
                .split("\n\n")
                .nth(1)
                .unwrap(),
            "When you stop working on an assignment, open your reply with one of two words. \
             FINISHED: means the work is finished and someone can check it. STUCK: means you \
             can't go further, including when you're waiting on a test run, a review or a \
             decision; say what you're waiting on in the same line. Don't write FINISHED: for \
             work that's merely paused, and don't invent other state words. Progress notes \
             while you're still working need no such line."
        );
        let three = vec!["A:".to_owned(), "B:".to_owned(), "C:".to_owned()];
        assert_eq!(
            render(Some("w"), None, &three, false)
                .split("\n\n")
                .nth(1)
                .unwrap(),
            "When you stop working on an assignment, open your reply with one of these exact \
             prefixes: A:, B:, C:. When you're waiting on a test run, a review or a decision, \
             say what you're waiting on in the same line, and don't use a finished word for \
             work that's merely paused. Don't invent other state words. Progress notes while \
             you're still working need no such line."
        );
        let one = vec!["ONLY:".to_owned()];
        assert!(render(None, None, &one, false).contains("one of these exact prefixes: ONLY:."));
    }

    #[test]
    fn the_cloud_paragraph_admits_no_watcher_reads_it() {
        assert_eq!(
            render(Some("cloudy"), Some("lead"), &default_markers(), true),
            "You are cloudy, and you answer to lead through agentctl.\n\n\
             When you stop working on an assignment, open your reply with one of two words. \
             DONE: means the work is finished and someone can check it. BLOCKED: means you \
             can't go further, including when you're waiting on a test run, a review or a \
             decision; say what you're waiting on in the same line. Don't write DONE: for work \
             that's merely paused, and don't invent other state words. Progress notes while \
             you're still working need no such line.\n\n\
             No watcher reads a cloud agent's verdict, so your reply is what a person reads. \
             Put the verdict word and the whole report in that reply, and don't assume anyone \
             is notified until they look. Message other agents with agentctl send where it's \
             available, never by typing into their terminal; messages to lead use --queue-only \
             unless you need proof of delivery in this turn. A successful send means the \
             message arrived, not that anyone acted on it; agentctl adv delivery receipt NAME \
             ID says where a message ended.\n\n\
             Run agentctl orientation to read this again."
        );
        assert!(render(None, None, &default_markers(), true)
            .contains("messages to your manager use --queue-only"));
    }

    #[test]
    fn a_slash_brief_travels_bare_in_every_form_the_harness_acts_on() {
        // The Python edition pins the same table; Rust's trim() set is
        // the contract, so \x1c stays (Python's strip() would eat it)
        // and a non-breaking space goes.
        for (brief, slash) in [
            ("/goal fix the parser", true),
            ("/goal\tfix the parser", true),
            ("/compact", true),
            ("/compact\n", true),
            ("  /goal fix it", true),
            ("\t/goal fix it", true),
            ("\u{a0}/goal fix it", true),
            ("/goal fix it\nand then ship it", false),
            ("/goal fix it\r\nmore", false),
            ("\u{1c}/goal fix it", false),
            ("/tmp/build.log shows it", false),
            ("fix /goal later", false),
            ("", false),
            ("/", false),
        ] {
            assert_eq!(slash_brief(brief), slash, "{brief:?}");
        }
    }

    #[test]
    fn markers_the_parsers_could_never_match_are_refused_with_a_reason() {
        let words = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        assert!(validate_markers(&words(&["DONE:", "BLOCKED:"])).is_ok());
        assert!(validate_markers(&words(&["ONLY:"])).is_ok());
        // A prefix of another marker still matches.
        assert!(validate_markers(&words(&["BLOCKED", "BLOCKED:"])).is_ok());
        assert!(validate_markers(&["X".repeat(64)]).is_ok());
        assert!(validate_markers(&(0..16).map(|n| format!("M{n}:")).collect::<Vec<_>>()).is_ok());
        for bad in [
            words(&[]),
            (0..17).map(|n| format!("M{n}:")).collect(),
            words(&[""]),
            vec!["X".repeat(65)],
            // 64 bytes is bytes, not characters.
            vec!["\u{e9}".repeat(33)],
            words(&["DONE:", "DONE:"]),
            words(&[" ", "DONE:"]),
            words(&[" DONE:"]),
            words(&["DONE: "]),
            words(&["\u{a0}DONE:"]),
            words(&["DONE:\u{a0}"]),
            words(&["DO\nNE:"]),
            words(&["DO\tNE:"]),
            words(&["DONE:\u{1b}"]),
            words(&["DONE:\u{202e}"]),
            words(&["DONE:\u{2066}"]),
            // Typed as a line feed, so the word would be taught
            // across two lines while the watcher kept the raw bytes.
            words(&["DO\u{2028}NE:"]),
            words(&["DO\u{2029}NE:"]),
            // Default-ignorable: a screen may render these away.
            words(&["DO\u{200b}NE:"]),
            words(&["DONE:\u{feff}"]),
            words(&["DONE:\u{fe0f}"]),
            words(&["DONE:\u{ad}"]),
            words(&["DONE:\u{e0041}"]),
            // The interlinear-annotation format characters Unicode
            // leaves out of that set render away just the same.
            words(&["DO\u{fff9}NE:"]),
            words(&["DO\u{fffa}NE:"]),
            words(&["DO\u{fffb}NE:"]),
            words(&["*DONE:"]),
            words(&["_DONE:"]),
            words(&["#DONE:"]),
            words(&["\u{25c6}DONE:"]),
            words(&["\u{25cf}DONE:"]),
            words(&["\u{23fa}DONE:"]),
            words(&["\u{2022}DONE:"]),
        ] {
            assert!(validate_markers(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            validate_markers(&words(&["DO\u{fff9}NE:"])).unwrap_err(),
            "marker 1 holds a control, direction, line-separator, \
             default-ignorable or interlinear-annotation character"
        );
    }

    #[test]
    fn done_markers_come_from_settings_and_fall_back_tolerantly() {
        let root = std::env::temp_dir().join(format!(
            "agentctl-orientation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let write = |text: &str| std::fs::write(root.join("settings.json"), text).unwrap();
        assert_eq!(markers(&root), (default_markers(), None));
        write(r#"{"done_markers": ["FINISHED:", "STUCK:"]}"#);
        assert_eq!(
            markers(&root),
            (vec!["FINISHED:".to_owned(), "STUCK:".to_owned()], None)
        );
        write(r#"{"done_markers": ["A:", "B:", "C:"]}"#);
        assert_eq!(markers(&root).0, ["A:", "B:", "C:"]);
        // Present but unusable: the default whole, with a warning
        // naming the key, so the drift isn't silent. One bad word
        // poisons the set rather than teaching half of it.
        for invalid in [
            r#"{"done_markers": []}"#,
            r#"{"done_markers": ["", "B:"]}"#,
            r#"{"done_markers": "DONE:"}"#,
            r#"{"done_markers": [1]}"#,
            r#"{"done_markers": ["DONE:", "DONE:"]}"#,
            r#"{"done_markers": ["FINISHED:", " STUCK:"]}"#,
            r#"{"done_markers": ["*DONE:"]}"#,
            "{\"done_markers\": [\"DO\\nNE:\"]}",
        ] {
            write(invalid);
            let (words, warning) = markers(&root);
            assert_eq!(words, default_markers(), "{invalid}");
            let warning = warning.unwrap_or_else(|| panic!("no warning for {invalid}"));
            assert!(warning.contains("done_markers"), "{warning}");
            assert!(warning.contains("using DONE: and BLOCKED:"), "{warning}");
        }
        // Absent and damaged stay silent, which is the parity the
        // Python reader can hold.
        for silent in [r#"{"done_markers": null}"#, "{}", "not json", "[1, 2]"] {
            write(silent);
            assert_eq!(markers(&root), (default_markers(), None), "{silent}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
