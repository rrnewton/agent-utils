//! Antigravity CLI (`agy`): launch arguments, screen phrases, and its conversation store.
//!
//! Facts here were read from Antigravity CLI 1.5.25 running in a Herdr pane:
//!
//! * `--model ID` picks the model. Every model id `agy models` lists carries its reasoning
//!   effort as a suffix (`gemini-4-neon-high`), and agy refuses `--effort` beside such a model,
//!   so the effort agentctl requires a launch to declare is checked against the id
//!   ([`effort_mismatch`]) and never passed as a flag.
//! * `--conversation ID` (alias `--resume`, short `-r`, inline `=` accepted) resumes a saved
//!   conversation; `--continue`/`-c` continues the most recent one. A new conversation's id is
//!   minted by agy itself: `--conversation` with an unknown id is refused, so agentctl cannot
//!   choose it in advance.
//! * The running process holds `<store>/conversations/<id>.db` and
//!   `<store>/presence/<id>.lock` open, `<store>` being `~/.gemini/antigravity-cli`; either names
//!   the conversation.
//! * An untrusted folder opens a trust screen ("Do you trust the contents of this project?").
//!   `--settings` takes session-only settings that are never saved, so a launch can trust its own
//!   working directory without changing the user's settings file.
//! * A command agy moves to the background leaves the turn idle while the footer counts it
//!   (`... · 1 task(s) · /tasks`); agy resumes the turn when the task ends.

use std::path::{Path, PathBuf};

use super::{FollowupPolicy, HarnessAdapter, ScreenMarkers};
use crate::submission::{composer_from, is_rule, join_rows, ComposerView};

/// Antigravity CLI.
pub struct Agy;

/// The trust screen's question.
pub const TRUST_QUESTION: &str = "Do you trust the contents of this project?";
/// The trust screen's accepting option.
pub const TRUST_ACCEPT: &str = "Yes, I trust this folder";

static MARKERS: ScreenMarkers = ScreenMarkers {
    // Shared with Claude Code; agy-specific queued rows (`▸ ... (alt+m to send immediately)`)
    // are checked only when `is_agy_screen` confirms an agy composer.
    queue_hints: &["Press up to edit queued messages"],
    approval: &["do you trust the contents of this project"],
    reply_bullets: &[],
    user_turn_glyphs: &['>'],
    tool_output_glyphs: &['⎿'],
    running_glyphs: &[],
    composer_placeholders: &[
        "Auto mode: edits & safe commands auto-approved",
        "Accept-edits mode: file edits auto-approved (shift+tab to cycle)",
        "Press up to edit queued messages",
    ],
};

impl HarnessAdapter for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity CLI"
    }

    fn markers(&self) -> &'static ScreenMarkers {
        &MARKERS
    }

    fn native_group_leader(&self, executable: &Path) -> bool {
        executable.file_name().is_some_and(|name| name == "agy")
    }

    fn structured_launch(&self) -> bool {
        true
    }

    fn launch_arguments(
        &self,
        model: Option<&str>,
        resume: Option<&str>,
    ) -> (Vec<String>, Vec<String>) {
        let mut arguments = Vec::new();
        if let Some(resume) = resume.filter(|value| !value.is_empty()) {
            arguments.extend(["--conversation".to_owned(), resume.to_owned()]);
        }
        if let Some(model) = model.filter(|value| !value.is_empty()) {
            arguments.extend(["--model".to_owned(), model.to_owned()]);
        }
        (arguments, Vec::new())
    }

    /// The effort is the model id's suffix, checked by [`effort_mismatch`]; agy takes no flag.
    fn reasoning_arguments(&self, _effort: &str) -> Option<Vec<String>> {
        Some(Vec::new())
    }

    fn split_conversation(&self, argv: &[String]) -> Option<super::Conversations> {
        Some(split(argv))
    }

    /// agy mints a new conversation's id itself; a fresh start carries no selector and the id
    /// is read from the files the process holds.
    fn fresh_arguments(&self, rest: Vec<String>, _conversation: &str) -> Option<Vec<String>> {
        Some(rest)
    }

    fn replay_arguments(&self, rest: Vec<String>, conversation: &str) -> Vec<String> {
        let mut arguments = vec!["--conversation".to_owned(), conversation.to_owned()];
        arguments.extend(rest);
        arguments
    }

    fn workspace_trust_arguments(&self, cwd: &Path, argv: &[String]) -> Vec<String> {
        trust_arguments(cwd, argv)
    }

    fn verified_submission(&self) -> bool {
        true
    }

    fn composer_view(&self, rows: &[(Vec<char>, Vec<char>)]) -> Option<ComposerView> {
        view_framed(rows)
    }

    fn trust_prompt(&self, screen: &str) -> bool {
        screen.contains(TRUST_QUESTION) && screen.contains(TRUST_ACCEPT)
    }

    /// A turn whose command agy moved to the background is still running: Herdr reads the
    /// quiet composer as idle, but the footer counts the task and agy resumes the turn when it
    /// ends.
    fn settle_herdr_state(&self, herdr_state: &str, screen: &str) -> Option<&'static str> {
        (herdr_state == "idle" && background_tasks(screen)).then_some("working")
    }

    fn followup_policy(&self) -> FollowupPolicy {
        FollowupPolicy::Always
    }

    fn followup_tui(&self) -> Option<&'static dyn crate::harness_tui::HarnessTui> {
        crate::harness_tui::followup_tui(Some("agy"))
    }

    fn held_sessions(&self, held: &[PathBuf]) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for id in held.iter().filter_map(|path| held_session_id(path)) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }
}

/// The effort a model id names as its last `-` segment, when that is one of agy's levels
/// (`gemini-4-neon-high` is `high`).
#[must_use]
pub fn model_effort(model: &str) -> Option<&'static str> {
    let suffix = model.rsplit_once('-')?.1;
    crate::profiles::effort_levels("agy")?
        .iter()
        .find(|level| **level == suffix)
        .copied()
}

/// Why a declared `effort` does not match `model`, or `None` when the model id ends in
/// `-<effort>`. agy has no effort of its own apart from the model id, so a launch with no model
/// (agy's default, whatever it is that day) cannot show that its declared effort holds.
#[must_use]
pub fn effort_mismatch(model: Option<&str>, effort: &str) -> Option<String> {
    match model {
        None => Some(format!(
            "agy carries reasoning effort in the model id; declare a model ending in -{effort} (see `agy models`)"
        )),
        Some(model) if model.ends_with(&format!("-{effort}")) => None,
        Some(model) => Some(format!(
            "agy model {model:?} does not carry the declared reasoning effort {effort:?}; agy takes the effort from the model id (pick the -{effort} model from `agy models`, or declare the effort the id names)"
        )),
    }
}

/// Session-only settings that trust `cwd`, unless the arguments already carry `--settings`
/// (agy takes one settings object; the caller's own wins and is left alone).
fn trust_arguments(cwd: &Path, argv: &[String]) -> Vec<String> {
    if argv
        .iter()
        .any(|value| value == "--settings" || value.starts_with("--settings="))
    {
        return Vec::new();
    }
    let Some(cwd) = cwd.to_str().filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    let settings = serde_json::json!({ "trustedWorkspaces": [cwd] });
    vec!["--settings".to_owned(), settings.to_string()]
}

/// Whether `line` carries a modal/dialog control phrase that belongs to a live selection menu,
/// confirmation prompt, or trust screen rather than a passive background-task drawer.
fn is_modal_status_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.contains("enter to select")
        || lower.contains("enter to confirm")
        || lower.contains("to navigate")
        || lower.contains("tab to amend")
        || lower.contains("esc to close")
        || lower.contains(&TRUST_QUESTION.to_ascii_lowercase())
        || lower.contains(&TRUST_ACCEPT.to_ascii_lowercase())
}

/// Whether `line` looks like a modal control or cancel row inside a framed band.
fn is_drawer_modal_line(line: &str) -> bool {
    is_modal_status_line(line) || line.trim().to_ascii_lowercase().contains("esc to cancel")
}

/// Whether `line` opens with a selection cursor or numbered menu option (`1. ...`, `2) ...`).
fn is_option_or_cursor_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with(['❯', '›', '▸']) {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && trimmed
            .as_bytes()
            .get(digits)
            .is_some_and(|b| matches!(b, b'.' | b')'))
        && trimmed
            .as_bytes()
            .get(digits + 1)
            .is_some_and(u8::is_ascii_whitespace)
}

/// Whether `character` is a task-status bullet or spinner glyph drawn in agy's background-task
/// drawer (`● [17:13:13] 15m timer running`, `○ ...`, or a braille spinner).
fn is_task_bullet(character: char) -> bool {
    matches!(
        character,
        '●' | '○' | '◉' | '◎' | '◌' | '•' | '✓' | '✗' | '⠋'..='⣿'
    )
}

/// Whether `band` (bounded by the bottom two horizontal rules) is agy's passive background-task
/// drawer paired with a live `N task(s)` status row below the last rule, and not a selection
/// menu or modal dialog.
fn is_background_task_drawer(band: &[(Vec<char>, Vec<char>)], status_below: &str) -> bool {
    if !background_tasks(status_below) || status_below.lines().any(is_modal_status_line) {
        return false;
    }
    let mut saw_task_bullet = false;
    let mut saw_non_empty = false;
    for (plain, _) in band {
        let line: String = plain.iter().collect();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        saw_non_empty = true;
        if is_drawer_modal_line(&line) || is_option_or_cursor_line(&line) {
            return false;
        }
        if trimmed.chars().next().is_some_and(is_task_bullet) {
            saw_task_bullet = true;
        } else if !saw_task_bullet {
            return false;
        }
    }
    saw_non_empty && saw_task_bullet
}

/// Extract a composer view when `rows[top + 1..bottom]` opens with `>` after optional
/// whitespace, keeping everything below `bottom` in `footer`.
fn parse_composer_band(
    rows: &[(Vec<char>, Vec<char>)],
    top: usize,
    bottom: usize,
) -> Option<ComposerView> {
    let body = &rows[top + 1..bottom];
    let first = body.first()?;
    let offset = first.0.iter().take_while(|c| c.is_whitespace()).count();
    if first.0.get(offset) != Some(&'>') {
        return None;
    }
    let (composer, composer_solid) = composer_from(body, offset + 1);
    Some(ComposerView {
        transcript: join_rows(&rows[..top]),
        composer,
        composer_solid,
        footer: join_rows(&rows[bottom + 1..]),
    })
}

/// Parse agy's composer between two horizontal rules (`───`), opening with `>`.
///
/// When a background task, timer, or cron is active, Antigravity CLI draws a third horizontal
/// rule beneath the composer wrapping a background-task drawer (`● [HH:MM:SS] ...`) above the
/// `N task(s) · /tasks` status line. When the bottom rule pair holds that passive task drawer
/// (never a selection menu or modal dialog), step up one rule pair to parse the real `>`
/// composer band and keep both the task drawer and the status row inside `view.footer`.
fn view_framed(rows: &[(Vec<char>, Vec<char>)]) -> Option<ComposerView> {
    let last_rule = rows.iter().rposition(|(plain, _)| is_rule(plain))?;
    let prev_rule = rows[..last_rule]
        .iter()
        .rposition(|(plain, _)| is_rule(plain))?;
    if let Some(view) = parse_composer_band(rows, prev_rule, last_rule) {
        return Some(view);
    }
    let status_below = join_rows(&rows[last_rule + 1..]);
    if is_background_task_drawer(&rows[prev_rule + 1..last_rule], &status_below) {
        let composer_top = rows[..prev_rule]
            .iter()
            .rposition(|(plain, _)| is_rule(plain))?;
        return parse_composer_band(rows, composer_top, prev_rule);
    }
    None
}

/// Whether `view` (from `composer_view("agy", screen)`) shows a running agy turn in its footer
/// (strictly below the composer's bottom rule, never in transcript text).
#[must_use]
pub fn footer_running(view: &ComposerView) -> bool {
    view.footer.lines().any(|line| {
        running_footer(line)
            || background_tasks(line)
            || line.contains("Press up to edit queued messages")
    })
}

/// Contiguous mid-turn queued-message rows (`▸ <text> (alt+m to send immediately)`) sitting
/// directly above the top composer rule in `view.transcript` (never earlier quoted transcript).
/// Only recognized when the footer also indicates a running/queued turn (`footer_running(view)`),
/// so a quoted queue row at the end of an otherwise idle transcript cannot trigger running/queued
/// detection or an urgent Escape.
#[must_use]
pub fn trailing_queued_rows(view: &ComposerView) -> Vec<String> {
    if !footer_running(view) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for line in view.transcript.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !found.is_empty() {
                break;
            }
            continue;
        }
        if queued_row(trimmed) {
            let body = trimmed
                .trim_start_matches('▸')
                .trim()
                .strip_suffix("(alt+m to send immediately)")
                .unwrap_or(trimmed)
                .trim();
            found.push(body.to_owned());
        } else {
            break;
        }
    }
    found.reverse();
    found
}

/// Whether `line` is agy's mid-turn queued-message row (`▸ <text> (alt+m to send immediately)`).
#[must_use]
pub fn queued_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('▸') && trimmed.contains("(alt+m to send immediately)")
}

/// Whether `line` is agy's running-turn footer (`esc to cancel` at the start of the footer
/// row, never a modal dialog's `Enter to select · Esc to cancel` or `Enter to confirm`).
#[must_use]
pub fn running_footer(line: &str) -> bool {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("enter to select")
        || lower.contains("enter to confirm")
        || lower.contains("to navigate")
        || lower.contains("tab to amend")
    {
        return false;
    }
    trimmed.starts_with("esc to cancel")
        && trimmed["esc to cancel".len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '·')
}

/// Whether the live footer (the last non-empty row) counts background tasks, as in
/// `auto · Gemini 4 Neon · high · 1 task(s) · /tasks`.
#[must_use]
pub fn background_tasks(screen: &str) -> bool {
    let Some(footer) = screen.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    footer.split('·').any(|segment| {
        let segment = segment.trim();
        segment
            .strip_suffix("task(s)")
            .map(str::trim)
            .and_then(|count| count.parse::<u32>().ok())
            .is_some_and(|count| count > 0)
    })
}

/// The conversation a held path names: `<id>` in `antigravity-cli/conversations/<id>.db`
/// (or its `-wal`/`-shm` companions) or `antigravity-cli/presence/<id>.lock`.
pub(crate) fn held_session_id(path: &Path) -> Option<String> {
    let parent = path.parent()?;
    let store = parent.parent()?;
    if store.file_name()? != "antigravity-cli" {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let id = match parent.file_name()?.to_str()? {
        "conversations" => name
            .strip_suffix(".db")
            .or_else(|| name.strip_suffix(".db-wal"))
            .or_else(|| name.strip_suffix(".db-shm"))?,
        "presence" => name.strip_suffix(".lock")?,
        _ => return None,
    };
    valid_id(id).then(|| id.to_owned())
}

/// agy's conversation ids are UUIDs.
fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.chars().enumerate().all(|(index, c)| match index {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Whether `argument` selects a conversation (`--conversation`, `--resume`, `--continue`,
/// `-r`, `-c`, inline or not).
#[must_use]
pub fn conversation_selector(argument: &str) -> bool {
    let key = argument.split_once('=').map_or(argument, |(key, _)| key);
    matches!(
        key,
        "--conversation" | "--resume" | "--continue" | "-r" | "-c"
    )
}

fn split(argv: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    let mut values = Vec::new();
    let mut rest = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let argument = &argv[index];
        let (key, inline) = match argument.split_once('=') {
            Some((key, value)) if key.starts_with('-') => (key, Some(value.to_owned())),
            _ => (argument.as_str(), None),
        };
        match key {
            "--continue" | "-c" => {
                if inline.is_some() {
                    return Err(format!(
                        "recorded agy argument {argument:?} gives a value to a flag"
                    ));
                }
                index += 1;
            }
            "--conversation" | "--resume" | "-r" => {
                let value = if let Some(value) = inline {
                    index += 1;
                    value
                } else {
                    if index + 1 >= argv.len() || argv[index + 1].starts_with('-') {
                        return Err(format!(
                            "recorded agy {key} has no conversation value and cannot be replayed"
                        ));
                    }
                    index += 2;
                    argv[index - 1].clone()
                };
                if value.is_empty() {
                    return Err(format!(
                        "recorded agy {key} has an empty conversation value"
                    ));
                }
                values.push(value);
            }
            _ => {
                rest.push(argument.clone());
                index += 1;
            }
        }
    }
    Ok((values, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    const ID: &str = "647077bd-ac38-4aec-a35a-33e4b535575d";

    #[test]
    fn launch_arguments_put_resume_and_model_before_the_callers_own() {
        let (before, after) = Agy.launch_arguments(Some("gemini-4-neon-high"), Some(ID));
        assert_eq!(
            before,
            strings(&["--conversation", ID, "--model", "gemini-4-neon-high"])
        );
        assert!(after.is_empty());
        assert_eq!(Agy.launch_arguments(None, None), (Vec::new(), Vec::new()));
    }

    #[test]
    fn every_resume_spelling_is_one_conversation_and_the_rest_is_kept() {
        for argv in [
            strings(&["--dangerously-skip-permissions", "--conversation", ID]),
            strings(&[
                "--dangerously-skip-permissions",
                &format!("--conversation={ID}"),
            ]),
            strings(&["--resume", ID, "--dangerously-skip-permissions"]),
            strings(&["-r", ID, "--dangerously-skip-permissions"]),
        ] {
            let (values, rest) = split(&argv).unwrap();
            assert_eq!(values, [ID]);
            assert_eq!(rest, strings(&["--dangerously-skip-permissions"]));
        }
        let (values, rest) = split(&strings(&["-c", "--model", "m"])).unwrap();
        assert!(values.is_empty());
        assert_eq!(rest, strings(&["--model", "m"]));
        assert!(split(&strings(&["--conversation"])).is_err());
        assert!(split(&strings(&["--conversation", "--model"])).is_err());
        assert!(split(&strings(&["--conversation="])).is_err());
    }

    #[test]
    fn the_declared_effort_must_be_the_model_ids_own() {
        assert_eq!(effort_mismatch(Some("gemini-4-neon-high"), "high"), None);
        assert_eq!(
            effort_mismatch(Some("claude-opus-5-5-medium"), "medium"),
            None
        );
        assert!(effort_mismatch(Some("gemini-4-neon-high"), "xhigh").is_some());
        assert!(effort_mismatch(Some("gemini-pro-orchestrator"), "high").is_some());
        assert!(effort_mismatch(None, "high").is_some());
        assert_eq!(Agy.reasoning_arguments("high"), Some(Vec::new()));
        assert_eq!(model_effort("gemini-4-neon-xhigh"), Some("xhigh"));
        assert_eq!(model_effort("gemini-4-hydrogen-medium"), Some("medium"));
        assert_eq!(model_effort("gemini-pro-orchestrator-neon"), None);
        assert_eq!(model_effort("plain"), None);
    }

    #[test]
    fn replay_selects_the_conversation_first() {
        assert_eq!(
            Agy.replay_arguments(strings(&["--model", "m"]), ID),
            strings(&["--conversation", ID, "--model", "m"])
        );
    }

    #[test]
    fn held_store_files_name_the_conversation_and_other_files_do_not() {
        let store = "/home/u/.gemini/antigravity-cli";
        let held = [
            PathBuf::from(format!("{store}/conversations/{ID}.db")),
            PathBuf::from(format!("{store}/conversations/{ID}.db-wal")),
            PathBuf::from(format!("{store}/presence/{ID}.lock")),
            PathBuf::from(format!("{store}/conversation_summaries.db")),
            PathBuf::from(format!("{store}/log/cli-20261207_093821.log")),
            PathBuf::from(format!("/elsewhere/conversations/{ID}.db")),
            PathBuf::from(format!("{store}/conversations/not-a-uuid.db")),
        ];
        assert_eq!(Agy.held_sessions(&held), [ID]);
        let other = "a177c392-32e1-4a4b-b46d-0734325c35c3";
        let two = [
            PathBuf::from(format!("{store}/presence/{ID}.lock")),
            PathBuf::from(format!("{store}/presence/{other}.lock")),
        ];
        assert_eq!(Agy.held_sessions(&two), [ID, other]);
    }

    #[test]
    fn launch_trusts_its_own_directory_for_the_session_only() {
        let extra = Agy.workspace_trust_arguments(Path::new("/w/slot"), &[]);
        assert_eq!(
            extra,
            strings(&["--settings", r#"{"trustedWorkspaces":["/w/slot"]}"#])
        );
        assert!(Agy
            .workspace_trust_arguments(Path::new("/w/slot"), &strings(&["--settings", "{}"]))
            .is_empty());
        assert!(Agy
            .workspace_trust_arguments(Path::new("/w/slot"), &strings(&["--settings={}"]))
            .is_empty());
    }

    #[test]
    fn the_trust_screen_is_recognised() {
        let screen = "Accessing workspace:\n\n/w\n\nDo you trust the contents of this project?\n\n> Yes, I trust this folder\n  No, exit\n";
        assert!(Agy.trust_prompt(screen));
        assert!(!Agy.trust_prompt("> Yes, I trust this folder"));
    }

    #[test]
    fn a_counted_background_task_keeps_an_idle_turn_working() {
        let busy =
            ">\n────\n? for shortcuts      auto · Gemini 4 Neon · high · 1 task(s) · /tasks\n";
        let quiet = ">\n────\n? for shortcuts      auto · Gemini 4 Neon · high\n";
        let scrollback = "  1 task(s) mentioned in a reply\n>\n? for shortcuts      auto · Gemini 4 Neon · high\n";
        assert_eq!(Agy.settle_herdr_state("idle", busy), Some("working"));
        assert_eq!(Agy.settle_herdr_state("idle", quiet), None);
        assert_eq!(Agy.settle_herdr_state("idle", scrollback), None);
        assert_eq!(Agy.settle_herdr_state("blocked", busy), None);
        assert_eq!(
            Agy.settle_herdr_state("idle", "auto · high · 0 task(s) · /tasks"),
            None
        );
    }

    #[test]
    fn selectors_are_recognised_with_or_without_a_value() {
        for argument in [
            "--conversation",
            "--conversation=x",
            "--resume",
            "-r",
            "-c",
            "--continue",
        ] {
            assert!(conversation_selector(argument), "{argument}");
        }
        assert!(!conversation_selector("--model"));
    }
}
