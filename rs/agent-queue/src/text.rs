//! The text rule: what a drainer types for a queued prompt's stored text.
//!
//! A drainer types a prompt into a terminal as one bracketed paste. A control character inside
//! it can end the paste early (`ESC [ 2 0 1 ~`) and turn the rest into key presses, act as a key
//! itself (a delete, an interrupt), or fail to pass at all (a NUL cannot be one argument of a
//! program). A bidirectional embedding, override or isolate changes the order in which a person
//! or a terminal program sees the text. So no such character is typed as it is:
//! [`show_controls`] keeps line feeds and tabs, turns carriage returns and Unicode line and
//! paragraph separators into line feeds, and writes every other control character (C0, DEL, C1)
//! and every direction control (U+202A-U+202E, U+2066-U+2069) as `\u{hex}`, such as `\u{1b}` for
//! ESC. Other format characters, such as the zero-width joiner inside an emoji sequence or a
//! variation selector, are kept.
//!
//! The rule is idempotent, since its output holds nothing it would change, and a text with
//! nothing to change comes back borrowed, byte for byte. A writer that changes a text keeps the
//! exact original in the item's [`RAW_TEXT`] field, and [`original`] reads it back.
//!
//! [`check`] decides whether a shown text can be typed at all: it refuses a text that is blank
//! (white space only) or larger than the caller's limit. A drainer files such an item in
//! `failed/` instead of holding the queue behind it, with a quarantine `error` that opens with
//! [`UNDELIVERABLE_KIND`]; an item that used up its delivery attempts opens with
//! [`OUT_OF_ATTEMPTS_KIND`] instead.

use std::borrow::Cow;
use std::fmt;
use std::fmt::Write as _;

use serde_json::{Map, Value};

/// The opening every daemon notice carries (#3131). Writers use
/// only this; parsers also accept [`LEGACY_DAEMON_PREFIX`], because
/// queued and historical messages still carry it.
pub const DAEMON_PREFIX: &str = "[agentctl daemon] ";

/// The daemon opening builds before #3131 wrote.
pub const LEGACY_DAEMON_PREFIX: &str = "[agentctl watch-agents] ";

/// The text after a daemon opening, current or legacy.
#[must_use]
pub fn strip_daemon_prefix(text: &str) -> Option<&str> {
    text.strip_prefix(DAEMON_PREFIX)
        .or_else(|| text.strip_prefix(LEGACY_DAEMON_PREFIX))
}

/// Item field holding the exact original text of an item whose stored `text` was changed by
/// [`show_controls`].
pub const RAW_TEXT: &str = "raw_text";

/// Opening word of the delivery error and quarantine `error` of an item that can never be typed:
/// blank, or too large once shown. Nothing of it was typed.
pub const UNDELIVERABLE_KIND: &str = "undeliverable";

/// Opening word of the delivery error and quarantine `error` of an item filed because its
/// recorded delivery attempts reached the drainer's bound. Earlier attempts may have reached
/// the terminal.
pub const OUT_OF_ATTEMPTS_KIND: &str = "out_of_attempts";

/// A text as [`show_controls`] returns it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Shown<'a> {
    /// The text to type.
    pub text: Cow<'a, str>,
    /// How many characters were written as `\u{hex}` escapes.
    pub escaped: usize,
}

impl Shown<'_> {
    /// Whether the text differs from its input at all: an escape, or a line break turned into a
    /// line feed.
    #[must_use]
    pub fn changed(&self) -> bool {
        matches!(self.text, Cow::Owned(_))
    }
}

/// Whether `character` is a bidirectional embedding, override or isolate (U+202A-U+202E,
/// U+2066-U+2069), which [`show_controls`] writes as an escape.
#[must_use]
pub fn is_direction_control(character: char) -> bool {
    matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Whether [`show_controls`] writes `character` as a `\u{hex}` escape.
#[must_use]
pub fn is_escaped(character: char) -> bool {
    !is_line_break(character)
        && character != '\n'
        && character != '\t'
        && (character.is_control() || is_direction_control(character))
}

/// A carriage return, NEL, or Unicode line or paragraph separator: typed as a line feed.
fn is_line_break(character: char) -> bool {
    matches!(character, '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Whether `text` holds a character that [`show_controls`] would write as an escape.
#[must_use]
pub fn has_escapable(text: &str) -> bool {
    text.chars().any(is_escaped)
}

/// `text` with its control and direction characters shown, as the module documentation
/// describes: line feeds and tabs kept, `\r\n`, a lone `\r`, NEL, U+2028 and U+2029 typed as a
/// line feed, and every other control character and every direction control written as
/// `\u{hex}` (lowercase, no padding).
#[must_use]
pub fn show_controls(text: &str) -> Shown<'_> {
    if !text
        .chars()
        .any(|character| is_escaped(character) || is_line_break(character))
    {
        return Shown {
            text: Cow::Borrowed(text),
            escaped: 0,
        };
    }
    let mut shown = String::with_capacity(text.len() + 16);
    let mut escaped = 0;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\r' {
            if characters.peek() == Some(&'\n') {
                characters.next();
            }
            shown.push('\n');
        } else if is_line_break(character) {
            shown.push('\n');
        } else if is_escaped(character) {
            let _ = write!(shown, "\\u{{{:x}}}", u32::from(character));
            escaped += 1;
        } else {
            shown.push(character);
        }
    }
    Shown {
        text: Cow::Owned(shown),
        escaped,
    }
}

/// The exact original text of an item: its [`RAW_TEXT`] when present, else its `text`.
#[must_use]
pub fn original(document: &Map<String, Value>) -> Option<&str> {
    document
        .get(RAW_TEXT)
        .and_then(Value::as_str)
        .or_else(|| document.get("text").and_then(Value::as_str))
}

/// Why a shown text cannot be typed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Undeliverable {
    /// The text is white space only.
    Blank,
    /// The text is larger than the limit of the way it is typed.
    TooLarge {
        /// The shown text's size in bytes.
        bytes: usize,
        /// The limit in bytes.
        limit: usize,
    },
}

impl fmt::Display for Undeliverable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blank => formatter.write_str("the prompt text is blank (white space only)"),
            Self::TooLarge { bytes, limit } => write!(
                formatter,
                "the prompt is {bytes} bytes with its control and direction characters shown as \
                 escapes, over the {limit}-byte limit for one typed prompt"
            ),
        }
    }
}

/// Whether the shown text `shown` can be typed: it must hold something other than white space,
/// and, with a `limit`, be at most that many bytes.
///
/// # Errors
///
/// [`Undeliverable`] names the reason it cannot.
pub fn check(shown: &str, limit: Option<usize>) -> Result<(), Undeliverable> {
    if shown.trim().is_empty() {
        return Err(Undeliverable::Blank);
    }
    match limit {
        Some(limit) if shown.len() > limit => Err(Undeliverable::TooLarge {
            bytes: shown.len(),
            limit,
        }),
        _ => Ok(()),
    }
}

/// The delivery error of an item that can never be typed: [`UNDELIVERABLE_KIND`], then `detail`.
#[must_use]
pub fn undeliverable(detail: &str) -> String {
    format!("{UNDELIVERABLE_KIND}: {detail}; nothing was typed")
}

/// Whether a delivery error or quarantine `error` names an item that can never be typed.
#[must_use]
pub fn is_undeliverable(detail: &str) -> bool {
    detail
        .strip_prefix(UNDELIVERABLE_KIND)
        .is_some_and(|rest| rest.starts_with(':'))
}

/// Whether a delivery error or quarantine `error` names an item filed out of attempts.
#[must_use]
pub fn is_out_of_attempts(detail: &str) -> bool {
    detail
        .strip_prefix(OUT_OF_ATTEMPTS_KIND)
        .is_some_and(|rest| rest.starts_with(':'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn controls_and_direction_characters_are_shown_and_line_breaks_become_line_feeds() {
        let cases: &[(&str, &str, usize)] = &[
            ("\u{1b}[33mwarn\u{1b}[0m", "\\u{1b}[33mwarn\\u{1b}[0m", 2),
            ("a\0b", "a\\u{0}b", 1),
            ("bell\u{7}", "bell\\u{7}", 1),
            ("del\u{7f}", "del\\u{7f}", 1),
            ("csi\u{9b}2J", "csi\\u{9b}2J", 1),
            ("vt\u{b}ff\u{c}", "vt\\u{b}ff\\u{c}", 2),
            ("one\r\ntwo", "one\ntwo", 0),
            ("50%\r100%", "50%\n100%", 0),
            ("nel\u{85}ls\u{2028}ps\u{2029}", "nel\nls\nps\n", 0),
            ("abc\u{202e}fed", "abc\\u{202e}fed", 1),
            (
                "\u{202a}\u{202b}\u{202c}\u{202d}\u{2066}\u{2067}\u{2068}\u{2069}",
                "\\u{202a}\\u{202b}\\u{202c}\\u{202d}\\u{2066}\\u{2067}\\u{2068}\\u{2069}",
                8,
            ),
            ("tab\tand\nnewline", "tab\tand\nnewline", 0),
        ];
        for (input, expected, escaped) in cases {
            let shown = show_controls(input);
            assert_eq!(shown.text, *expected, "{input:?}");
            assert_eq!(shown.escaped, *escaped, "{input:?}");
            assert_eq!(shown.changed(), input != expected, "{input:?}");
            assert!(!has_escapable(&shown.text), "{input:?}");
        }
    }

    #[test]
    fn clean_text_and_other_format_characters_come_back_borrowed() {
        for text in [
            "plain words",
            "family \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} and \u{2764}\u{fe0f}",
            "bom\u{feff} zwnj\u{200c}",
            "",
        ] {
            let shown = show_controls(text);
            assert!(matches!(shown.text, Cow::Borrowed(_)), "{text:?}");
            assert_eq!(shown.escaped, 0);
            assert!(!shown.changed());
        }
    }

    #[test]
    fn showing_is_idempotent() {
        let input = "x\u{1b}]0;title\u{7}\r\ny\u{2067}z\u{0}";
        let once = show_controls(input).text.into_owned();
        let twice = show_controls(&once);
        assert_eq!(twice.text, once);
        assert!(!twice.changed());
    }

    #[test]
    fn check_refuses_only_blank_or_oversized_text() {
        assert_eq!(check(" \n\t ", None), Err(Undeliverable::Blank));
        assert_eq!(check("", Some(10)), Err(Undeliverable::Blank));
        assert_eq!(check("\\u{1b}", Some(6)), Ok(()));
        assert_eq!(
            check("\\u{1b}", Some(5)),
            Err(Undeliverable::TooLarge { bytes: 6, limit: 5 })
        );
        assert_eq!(check(&"x".repeat(1 << 20), None), Ok(()));
        // A control character alone is not blank once shown.
        assert_eq!(check(&show_controls("\u{1b}").text, None), Ok(()));
    }

    #[test]
    fn kinds_open_the_error_and_are_recognised_only_there() {
        let error = undeliverable(&Undeliverable::Blank.to_string());
        assert!(error.starts_with("undeliverable: the prompt text is blank"));
        assert!(error.ends_with("; nothing was typed"));
        assert!(is_undeliverable(&error));
        assert!(!is_undeliverable("pane w1:p1: undeliverable: quoted"));
        assert!(!is_undeliverable("undeliverables"));
        assert!(is_out_of_attempts(
            "out_of_attempts: message m reached the bound"
        ));
        assert!(!is_out_of_attempts(&error));
    }

    #[test]
    fn original_prefers_the_raw_text() {
        let kept = json!({"text": "\\u{1b}[1m", "raw_text": "\u{1b}[1m"});
        assert_eq!(original(kept.as_object().unwrap()), Some("\u{1b}[1m"));
        let plain = json!({"text": "hello"});
        assert_eq!(original(plain.as_object().unwrap()), Some("hello"));
        assert_eq!(original(json!({}).as_object().unwrap()), None);
    }
}
