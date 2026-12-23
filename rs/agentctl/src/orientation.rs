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
/// teaches and watches for: a list of non-empty strings. With exactly
/// two, the order is finished, then blocked. Absent or unusable is
/// the `DONE:` / `BLOCKED:` default.
pub(crate) const DONE_MARKERS_KEY: &str = "done_markers";

/// The verdict words when the registry doesn't set its own.
pub(crate) fn default_markers() -> Vec<String> {
    vec!["DONE:".to_owned(), "BLOCKED:".to_owned()]
}

/// The registry's verdict words from `settings.json`, read tolerantly
/// like the other keys: anything that isn't a non-empty list of
/// non-empty strings is the default, because a damaged settings file
/// must never stop a start or a help command.
pub(crate) fn markers(registry: &Path) -> Vec<String> {
    let SettingValue::Value(value) = setting_value(registry, DONE_MARKERS_KEY) else {
        return default_markers();
    };
    let Some(items) = value.as_array() else {
        return default_markers();
    };
    let markers: Option<Vec<String>> = items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|marker| !marker.is_empty())
                .map(str::to_owned)
        })
        .collect();
    match markers {
        Some(markers) if !markers.is_empty() => markers,
        _ => default_markers(),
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
        assert_eq!(markers(&root), default_markers());
        write(r#"{"done_markers": ["FINISHED:", "STUCK:"]}"#);
        assert_eq!(markers(&root), ["FINISHED:", "STUCK:"]);
        write(r#"{"done_markers": ["A:", "B:", "C:"]}"#);
        assert_eq!(markers(&root), ["A:", "B:", "C:"]);
        for invalid in [
            r#"{"done_markers": []}"#,
            r#"{"done_markers": ["", "B:"]}"#,
            r#"{"done_markers": "DONE:"}"#,
            r#"{"done_markers": [1]}"#,
            r#"{"done_markers": null}"#,
            "{}",
            "not json",
        ] {
            write(invalid);
            assert_eq!(markers(&root), default_markers(), "{invalid}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
