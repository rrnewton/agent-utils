//! The owner's settings that live on the server and are shared by every device.
//! `#457 settings-server-side`.
//!
//! The owner, 2026-10-23: "I THOUGHT all my settings were persisted and server side. …
//! anything with the messaging data model should be server side (like mark read), but
//! something like text size should stay client side. It would be NICE if these corresponded
//! to top-level groups under Settings. Like 'Screen and keys' could say in small/faint font
//! '(client side)' after its title. Everything else server side, and that one section
//! client side."
//!
//! So the division is by Settings section, and this module is the server side of it:
//!
//! * **Screen and keys stays on the device** — text size (`msg-scale`), reading width
//!   (`width`), control-bar placement (`bar-placement`), Enter sends (`enter-sends`),
//!   single keys (`single-keys`), where Slack links open (`slack-open`: whether that app
//!   is installed is this device's own business, `#481 slack-app-deep-link`), and the
//!   composer-grow box beside the composer (`composer-grow`, a screen-layout choice with
//!   no Settings row of its own). None of those keys appears below, and the section's
//!   heading says "(client side)".
//! * **Everything else is here** — one document for the owner (this server has one), a row
//!   per key, **per-key last-writer-wins on the server's clock**. That is the two-party
//!   shape `ai_docs/transient/2026-10-23-replication-model.md` §4 gives small owner
//!   choices: the server serializes writes, `updated_ms` is its one clock, and every page
//!   converges by taking the entry with the newer stamp.
//!
//! Two settings moved section to make the rule true, and the page says so where they sit:
//! **Collapsed message lines** left Screen and keys for Messages (it decides how much of
//! a message is shown, like Combining and Rich headers beside it), so it syncs. The
//! read-aloud pace and voice, the thread pack/unpack choices and sort order, and the
//! hidden link kinds have their controls on the main screen rather than in a Settings
//! section; they are messaging choices, so they sync too. The microphone knobs sit in
//! Voice agent, so by the owner's one-section rule they sync as well.
//!
//! Not settings, and deliberately not here: drafts and the outbox (the owner's unsent
//! words, which the replication model keeps on the device until sent), dismissed sends
//! kept for Undo, the saved message cache (a replica of the server, not a choice), the
//! per-window column layout (`columns`, one window's own by `#281 view-keys`), the
//! read strip's dragged position (`read-steer-offset`, a place on one desk's screen),
//! the active channel and other UI state, the census of who has spoken where (a cache of
//! what was read; the owner's choices about those accounts sync, `#488`), and the token. Settings that
//! were already server-side keep their own homes — voice send approval, the voice
//! prompt and post prefix, noise rules, channel aliases and upstream-clear — and are not
//! duplicated here.
//!
//! A key's value is the exact string the page keeps in `localStorage` under that key.
//! The server stores it unparsed: the page's own `stored…` readers clamp and default
//! whatever they find, on every device, so a value written by a newer page degrades on
//! an older one the way a corrupt local entry always has. One value is also READ here,
//! by the same rule: the thread card lines (`#522 thread-card-max-lines`,
//! [`crate::threads::card_max_lines`]), which decide when a thread is named, and are
//! never refused for their contents. What the server does decide
//! is WHICH keys exist ([`SYNCED_KEYS`]) and how large a value may be
//! ([`MAX_VALUE_BYTES`]): an unknown key is refused, so this cannot become a general
//! key-value store a caller stuffs channel text into. No MCP tool reaches it, for the
//! `#39` reason: a model that could change how its owner's messages are marked and
//! shown could hide them from him.

use serde::{Deserialize, Serialize};

/// Every `localStorage` key whose setting lives on the server, in the order the page
/// declares them. The page's `SYNCED_SETTING_KEYS` in `web/src/core/settings/keys.ts` must name the same
/// set; a test below reads that file and compares, so the two cannot drift apart
/// silently — a key only the page syncs would be refused here and spin its retry
/// forever, and a key only here would sit unsynced while its section implied otherwise.
pub const SYNCED_KEYS: &[&str] = &[
    // Voice agent: resuming, arriving-message relay, reading aloud, canned prompts, mic.
    "vibe-talk.voice.resume",
    "vibe-talk.voice.relay",
    "vibe-talk.voice.read-audio-source",
    "vibe-talk.voice.read-speed",
    // The Wit.ai voice chosen in Settings, when read-aloud uses that
    // provider's catalogue. `#552 wit-tts-provider`.
    "vibe-talk.voice.wit-voice",
    "vibe-talk.voice.prompts",
    "vibe-talk.voice.mic",
    // Messages: own messages, empty, combining, rich headers, message links (`#543
    // in-app-message-links`), collapsed lines (moved here from Screen and keys), and the
    // link kinds the search bar can hide.
    "vibe-talk.voice.read-mode",
    "vibe-talk.voice.mark-own-read",
    "vibe-talk.voice.hide-empty",
    // Show system messages (`#3453 vibe-talk-system-messages`): whether the
    // server's own infrastructure threads stand where they are instead of
    // hiding. Off unless it says "1". The key exists before anything reads
    // it — the contract slice reserves it so the page slice (`#3469`) needs
    // no server edit, and this server never reads it back: the page
    // translates the toggle into `include_system=true` on its reads.
    "vibe-talk.voice.show-system-messages",
    "vibe-talk.voice.combine",
    "vibe-talk.voice.rich-headers",
    "vibe-talk.voice.in-app-links",
    // The view a sent card's Open in channel lands in (`#580 open-in-chat-jump`).
    "vibe-talk.voice.open-in-view",
    // What e does after marking Done: stay, next message, or next unread
    // (`#1321 after-done-setting`).
    "vibe-talk.voice.after-done",
    // Light, Dark or System (`#1845 vibe-talk-appearance-setting`).
    "vibe-talk.voice.appearance",
    // The accent-family preset (`#1961 vibe-talk-colour-themes`).
    "vibe-talk.voice.colour-theme",
    // Per-scheme theme configurations (`#2155 vibe-talk-theme-settings-pane`).
    "vibe-talk.voice.theme-light",
    "vibe-talk.voice.theme-dark",
    // Where a Documents React posts (`#2006 vibe-talk-documents-react`).
    "vibe-talk.voice.documents-react-policy",
    "vibe-talk.voice.collapsed-lines",
    "vibe-talk.voice.hidden-link-kinds",
    // Whether the search bar's Links view writes each link as its address (`#620 link-url-chip`).
    "vibe-talk.voice.link-raw-urls",
    // Summarize collapsed messages (`#564 message-summary-toggle`). The server reads it too
    // ([`summarize_collapsed`]): with it off, no message summary is generated.
    "vibe-talk.voice.summarize-collapsed",
    // Threads view: pack/unpack, each thread's own choice, main rows, order, card fold.
    "vibe-talk.voice.threads-unpacked",
    // Unpacked's scope and the reader's K (`#2691 vibe-talk-thread-list-pack-unpack-last-k`).
    "vibe-talk.voice.threads-unpack-scope",
    "vibe-talk.voice.threads-unpack-last-k",
    "vibe-talk.voice.thread-card-states",
    "vibe-talk.voice.threads-main",
    "vibe-talk.voice.thread-order",
    "vibe-talk.voice.thread-card-folded",
    // Thread card lines: the most lines a card shows of its root, past which the root is
    // split or summarised (`#522 thread-card-max-lines`). The one value the server reads
    // itself ([`crate::threads::card_max_lines`]): it decides when a thread is named.
    "vibe-talk.voice.thread-card-max-lines",
    // How much of a message a reply's quote must cover for the reply to mark it read
    // (`#728 vt-quote-read-threshold`).
    "vibe-talk.voice.quote-read-percent",
    // Mark read on reply: whether a sent reply marks what it answers read at all, and the
    // guards that can hold it back (a small quote, Fold read). All on unless turned off.
    "vibe-talk.voice.mark-read-on-reply",
    "vibe-talk.voice.mark-read-quote-guard",
    "vibe-talk.voice.mark-read-fold-guard",
    "vibe-talk.voice.mark-read-nonquote",
    "vibe-talk.voice.mark-read-final-guard",
    "vibe-talk.voice.mark-read-first-guard",
    "vibe-talk.voice.mark-read-first-percent",
    "vibe-talk.voice.mark-read-long-words",
    // Channels: who is who, the owner's choice of which account is him, the coding agent,
    // a person or another bot. `#488 slack-app-agents`.
    "vibe-talk.voice.identities",
    // Per-document starred/hidden state (`#1265 documents-star-hide`): a JSON map
    // by canonical document key, kept per item as the thread-card states are.
    "vibe-talk.voice.doc-states",
    // Each document's bookmark (`#3400 document-bookmarks`), in a key of its
    // own rather than inside the one above: a tab still running a page from
    // before bookmarks existed rewrites that value whole on its next star,
    // and a key it has never heard of is one it can't erase.
    "vibe-talk.voice.doc-bookmarks",
    // Hidden glossary display terms (`#2714`): a JSON array, display-only.
    "vibe-talk.voice.glossary-hidden",
    // The dismissed summaries-health failure's identity (class and kind), so the
    // banner stays down for that one failure on every device
    // (`#2720 vibe-talk-summaries-banner-dismiss`).
    "vibe-talk.voice.summarizer-banner-dismissed",
    // Whether composer drafts auto-sync across devices (`#1840
    // vibe-talk-draft-sync-across-devices`). On unless turned off; the
    // Save draft button syncs either way.
    "vibe-talk.draft-autosync",
    // Channels hidden from the bar's picker (`#3418 hide-channel`): a JSON
    // array of channel ids, display-only. The server never reads it back
    // into the channel list, so a hidden channel stays searchable and in
    // the CLI; Remove is the separate server state that takes one away.
    "vibe-talk.voice.picker-hidden-channels",
];

/// Summarize collapsed messages: `"1"` is on; anything else, or nothing held, is off.
/// `#564 message-summary-toggle`.
pub const SUMMARIZE_COLLAPSED_KEY: &str = "vibe-talk.voice.summarize-collapsed";

/// Whether the owner has asked for collapsed messages to be summarised, by the synced setting.
///
/// OFF unless it says `"1"`, as on the page: the owner, 2026-10-26, "I'm actually really NOT
/// liking the summaries of collapsed messages". Every summary is a paid model call, so a page that
/// still asks with the setting off — an older script, another client — is refused rather than
/// served ([`crate::http::api::message_summary`]). Thread-card summaries are the thread namer's
/// and do not read it.
#[must_use]
pub fn summarize_collapsed(settings: &[SyncedSetting]) -> bool {
    settings
        .iter()
        .rev()
        .find(|setting| setting.key == SUMMARIZE_COLLAPSED_KEY)
        .and_then(|setting| setting.value.as_deref())
        == Some("1")
}

/// The largest value one synced setting may hold, in bytes.
///
/// Generous against what the page actually writes — the largest is the thread-card
/// states, a few hundred short pairs as JSON — and small against anything else: a
/// setting is a choice, never message text, and a bound is what keeps it that way.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

/// The most entries one write may carry: every synced key at once, with room to grow.
pub const MAX_ENTRIES: usize = 64;

/// One synced setting as the server holds it: the key, its value (`None` in a write
/// means "forget it", the owner's choice returning to the shipped default), and when
/// the server took it, on its own clock — the stamp per-key last-writer-wins compares.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SyncedSetting {
    /// The `localStorage` key, one of [`SYNCED_KEYS`].
    pub key: String,
    /// The exact string the page keeps under that key, or `None` for no value held.
    pub value: Option<String>,
    /// When the server accepted this value, milliseconds since the Unix epoch.
    pub updated_ms: i64,
}

/// Why a write of synced settings was refused, in words the caller can be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A key that is not one of [`SYNCED_KEYS`].
    UnknownKey(String),
    /// A value over [`MAX_VALUE_BYTES`].
    ValueTooLarge(String),
    /// More than [`MAX_ENTRIES`] entries in one write.
    TooManyEntries,
    /// The same key twice in one write, which would make "last" mean two things.
    DuplicateKey(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::UnknownKey(key) => {
                write!(f, "{key} is not a setting this server keeps")
            }
            Refusal::ValueTooLarge(key) => {
                write!(f, "the value for {key} is larger than a setting may be")
            }
            Refusal::TooManyEntries => write!(f, "too many settings in one write"),
            Refusal::DuplicateKey(key) => write!(f, "{key} appears twice in one write"),
        }
    }
}

/// Check one write's entries before any of them is stored, so a refused write changes
/// nothing at all.
///
/// # Errors
///
/// The first [`Refusal`] the entries earn.
pub fn validate(entries: &[(String, Option<String>)]) -> Result<(), Refusal> {
    if entries.len() > MAX_ENTRIES {
        return Err(Refusal::TooManyEntries);
    }
    let mut seen = std::collections::BTreeSet::new();
    for (key, value) in entries {
        if !SYNCED_KEYS.contains(&key.as_str()) {
            return Err(Refusal::UnknownKey(key.clone()));
        }
        if !seen.insert(key.as_str()) {
            return Err(Refusal::DuplicateKey(key.clone()));
        }
        if value.as_ref().is_some_and(|v| v.len() > MAX_VALUE_BYTES) {
            return Err(Refusal::ValueTooLarge(key.clone()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_messages_are_summarised_only_when_the_setting_says_1() {
        let held = |value: Option<&str>| {
            vec![SyncedSetting {
                key: SUMMARIZE_COLLAPSED_KEY.to_owned(),
                value: value.map(str::to_owned),
                updated_ms: 1,
            }]
        };
        assert!(!summarize_collapsed(&[]), "nothing held is off");
        assert!(!summarize_collapsed(&held(None)));
        assert!(!summarize_collapsed(&held(Some("0"))));
        assert!(!summarize_collapsed(&held(Some("true"))));
        assert!(summarize_collapsed(&held(Some("1"))));
        assert!(SYNCED_KEYS.contains(&SUMMARIZE_COLLAPSED_KEY));
    }

    #[test]
    fn the_page_and_the_server_name_the_same_synced_keys() {
        let page = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/web/src/core/settings/keys.ts"
        ))
        .expect("the page's settings keys");
        let start = page
            .find("export const SYNCED_SETTING_KEYS: readonly string[] = [")
            .expect("the page declares its synced keys");
        let rest = &page[start..];
        let end = rest.find("];").expect("the declaration ends");
        let block = &rest[..end];
        let mut page_keys: Vec<&str> = SYNCED_KEYS
            .iter()
            .copied()
            .filter(|key| block.contains(&format!("\"{key}\"")))
            .collect();
        page_keys.sort_unstable();
        let mut server_keys: Vec<&str> = SYNCED_KEYS.to_vec();
        server_keys.sort_unstable();
        assert_eq!(page_keys, server_keys, "every server key is on the page");
        // And nothing more: every quoted key-shaped string in the block is a server key.
        for quoted in block.split('"').skip(1).step_by(2) {
            assert!(
                SYNCED_KEYS.contains(&quoted),
                "the page syncs {quoted}, which the server would refuse"
            );
        }
    }

    #[test]
    fn document_star_hide_state_is_a_synced_key() {
        // `#1265 documents-star-hide`: per-document state syncs like the
        // per-thread card states beside it.
        assert!(SYNCED_KEYS.contains(&"vibe-talk.voice.doc-states"));
        // `#3400`: the bookmarks sync in a key of their own, so a page from
        // before them can't erase them by rewriting the flags.
        assert!(SYNCED_KEYS.contains(&"vibe-talk.voice.doc-bookmarks"));
        assert!(validate(&[(
            "vibe-talk.voice.doc-bookmarks".into(),
            Some(r#"{"github:o/r@main:a.md":{"b":7,"w":"0123456789abcdef"}}"#.into()),
        )])
        .is_ok());
        assert!(validate(&[(
            "vibe-talk.voice.doc-states".into(),
            Some(r#"{"github:o/r@main:a.md":{"s":1,"h":1}}"#.into()),
        )])
        .is_ok());
    }

    #[test]
    fn the_system_messages_toggle_is_a_synced_key_before_anything_reads_it() {
        // `#3453`: the key rides the contract slice so `#3469`'s page toggle
        // needs no server edit. Nothing reads it yet, on either side.
        assert!(SYNCED_KEYS.contains(&"vibe-talk.voice.show-system-messages"));
        assert!(validate(&[(
            "vibe-talk.voice.show-system-messages".into(),
            Some("1".into()),
        )])
        .is_ok());
    }

    #[test]
    fn screen_and_keys_keys_are_not_synced() {
        for local in [
            "vibe-talk.voice.msg-scale",
            "vibe-talk.voice.width",
            "vibe-talk.voice.bar-placement",
            "vibe-talk.voice.enter-sends",
            "vibe-talk.voice.single-keys",
            "vibe-talk.voice.composer-grow",
            "vibe-talk.token",
        ] {
            assert!(
                !SYNCED_KEYS.contains(&local),
                "{local} is per-device and must stay off the server"
            );
        }
    }

    #[test]
    fn validation_refuses_what_the_server_does_not_keep() {
        let own = SYNCED_KEYS[0].to_owned();
        assert!(validate(&[(own.clone(), Some("on".into()))]).is_ok());
        assert_eq!(
            validate(&[("vibe-talk.voice.msg-scale".into(), Some("2".into()))]),
            Err(Refusal::UnknownKey("vibe-talk.voice.msg-scale".into()))
        );
        assert_eq!(
            validate(&[(own.clone(), Some("x".repeat(MAX_VALUE_BYTES + 1)))]),
            Err(Refusal::ValueTooLarge(own.clone()))
        );
        assert_eq!(
            validate(&[(own.clone(), None), (own.clone(), None)]),
            Err(Refusal::DuplicateKey(own))
        );
    }
}
