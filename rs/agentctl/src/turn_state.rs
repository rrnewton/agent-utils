//! What a running turn looks like from outside: how long it has run, the input waiting behind
//! it, and the agentctl queue backlog (#570 agent-progress-monitoring).
//!
//! A harness that is inside a turn does not take new input the way an idle one does. Codex puts
//! a follow-up typed during a turn in its `Queued follow-up inputs` block and submits that block
//! only when the turn ends; Claude Code holds it as a queued message until its next tool
//! boundary; Muse steers the running turn with Enter but holds a Tab-queued input for the next
//! turn. Each of those counts as "the prompt left the composer", so a send that reports a
//! delivery can still be a message nobody has read. One lane stayed inside a single Codex turn
//! for 46 h 54 m while every message sent to it waited in that block, and `status` said only
//! `working`.
//!
//! This module reads the visible screen for the running-turn row (its elapsed timer and token
//! counter) and for each harness's queued-input block, and reads the agent's agentctl queue for
//! prompts still waiting and for prompts typed since the turn began. Everything here is a pure
//! function of a screen and a queue directory, so tests drive it with captured screens.
//!
//! A queue scan counts only input it can prove (#3046 turn-state-state-failures): the drain's
//! own item reader decides what a prompt is, and damaged lanes, items and set-aside evidence,
//! identifiers in several phases and a read cap are named in [`Backlog::errors`] instead of
//! counted as waiting, deliverable or absent. A queued block taller than the turn window is
//! read whole when it ends in that window; an old block above it is not revived.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::{json, Map, Value};

/// Bottom screen rows a queued-input block must end in, and the rows left after accepted
/// blocks are set aside that are searched for the running-turn row. A Codex queue block of
/// several long inputs sits under the timer row, so this is wider than the prompt window the
/// watcher uses; a taller block does not push its own timer row out of the search.
const TURN_WINDOW_ROWS: usize = 60;
/// Bottom rows searched for a footer that says a turn is running.
const FOOTER_ROWS: usize = 12;
/// Characters kept of each queued input's first row.
const PREVIEW_CHARS: usize = 100;
/// Queue items read per directory. Names are enumerated and sorted first, so a backlog past
/// this is a deterministic proved part and a named truncation, never an exact total.
const QUEUE_SCAN_LIMIT: usize = 2000;
/// Queue errors named in full; the rest are counted in [`Backlog::errors_omitted`].
const QUEUE_ERROR_LIMIT: usize = 16;
/// Characters kept of one queue error, on one line.
const QUEUE_ERROR_CHARS: usize = 512;
/// Bounded second looks at an identifier in several phases, while a drain move can explain
/// it (the #3041 settled pattern); what still stands after them is the answer.
const SETTLED_LOOKS: usize = 5;

/// Which kind of queue holds inputs the harness has not submitted yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessQueue {
    /// Codex's `Queued follow-up inputs` (or `Messages to be submitted at end of turn`): submitted
    /// only when the running turn ends.
    CodexEndOfTurn,
    /// Codex's `Messages to be submitted after next tool call`: submitted at the next tool boundary.
    CodexNextToolCall,
    /// Claude Code's queued messages (`Press up to edit queued messages`): taken at its next tool
    /// boundary or when the turn ends.
    ClaudeQueued,
    /// Muse's `Queued input` block: submitted when the turn ends.
    MuseQueued,
}

impl HarnessQueue {
    /// Whether inputs in this queue wait for the whole turn to end, not merely a tool boundary.
    #[must_use]
    pub const fn waits_for_turn_end(self) -> bool {
        matches!(self, Self::CodexEndOfTurn | Self::MuseQueued)
    }

    /// One clause naming the queue and when the harness submits it.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::CodexEndOfTurn => {
                "in Codex's queued follow-up inputs, submitted only when the turn ends"
            }
            Self::CodexNextToolCall => "in Codex's queue for the next tool call",
            Self::ClaudeQueued => {
                "in Claude Code's queued messages, taken at its next tool boundary"
            }
            Self::MuseQueued => "in Muse's queued input, submitted when the turn ends",
        }
    }
}

/// What the visible screen says about the running turn.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ScreenTurn {
    /// A running-turn row is on screen.
    pub running: bool,
    /// Seconds on that row's elapsed timer.
    pub timer_seconds: Option<u64>,
    /// What the timer measures: `turn` (Codex, Claude Code) or `step` (Muse's row times the
    /// current step, not the whole turn).
    pub timer_scope: Option<&'static str>,
    /// The token counter on that row, when it shows one (Claude Code's `↓ 8.4k tokens`).
    pub tokens: Option<u64>,
    /// Inputs the harness holds for later, per the queued-input blocks on screen.
    pub queued: usize,
    /// Whether `queued` is a count of drawn items; Claude Code's hint and a Muse
    /// heading drawing no item prove only one or more.
    pub queued_exact: bool,
    /// The first row of each queued input, bounded.
    pub queued_preview: Vec<String>,
    /// Which queue holds them; the one that waits longest when two show.
    pub queue: Option<HarnessQueue>,
}

/// Seconds in an elapsed timer such as `46h 54m 14s`, `10m 30s`, `8s`, or `2d 3h`. Every word
/// must be a number with a `d`, `h`, `m`, or `s` suffix.
#[must_use]
pub fn parse_elapsed(text: &str) -> Option<u64> {
    let mut total: u64 = 0;
    let mut words = 0;
    for word in text.split_whitespace() {
        let unit = word.chars().last()?;
        let digits = &word[..word.len() - unit.len_utf8()];
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let value: u64 = digits.parse().ok()?;
        let scale = match unit {
            'd' => 86_400,
            'h' => 3_600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        total = total.checked_add(value.checked_mul(scale)?)?;
        words += 1;
    }
    (words > 0).then_some(total)
}

/// A token count such as `8.4k tokens`, `↓ 812 tokens`, or `↑ 1.2m tokens`: a plain decimal
/// only, so `inf`, `NaN`, a sign or an exponent a screen happens to hold is no counter, and a
/// plain number too large to count does not saturate to [`u64::MAX`] (#3046).
fn parse_tokens(segment: &str) -> Option<u64> {
    let segment = segment
        .trim()
        .trim_start_matches(['↓', '↑'])
        .trim()
        .strip_suffix("tokens")?
        .trim();
    let (number, scale) = match segment.chars().last()? {
        'k' => (&segment[..segment.len() - 1], 1_000.0),
        'm' => (&segment[..segment.len() - 1], 1_000_000.0),
        _ => (segment, 1.0),
    };
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (number, None),
    };
    if !(whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.is_none_or(|fraction| {
            !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
        && (!whole.is_empty() || fraction.is_some()))
    {
        return None;
    }
    let scaled = number.parse::<f64>().ok()? * scale;
    (scaled.is_finite() && scaled >= 0.0 && scaled.round() < 18_446_744_073_709_551_616.0)
        .then(|| scaled.round() as u64)
}

/// Glyphs that open a harness's running-turn row at column 0: Codex's `•`/`◦`, Muse's `◆`/`◇`/`◈`,
/// and Claude Code's spinner frames ([`crate::harness::running_glyphs`]).
use crate::harness::running_glyphs;

/// The running-turn row's timer and tokens, when `line` is one: a row at column 0 that opens
/// with a running glyph and ends in a parenthesized group whose first segment is an elapsed time
/// and which says `esc to interrupt` (Codex, Muse, older Claude Code) or carries a token counter
/// (Claude Code, whose newer builds put `esc to interrupt` in the footer). Tool output, which is
/// indented, and prose, which has no such group, are not rows.
fn running_row(line: &str) -> Option<(Option<u64>, Option<u64>, &'static str)> {
    let line = line.trim_end();
    let glyph = line.chars().next()?;
    if !running_glyphs().contains(&glyph) {
        return None;
    }
    let rest = line[glyph.len_utf8()..].strip_prefix([' ', '\u{a0}'])?;
    let group = rest.strip_suffix(')')?;
    let open = group.rfind('(')?;
    let segments: Vec<&str> = group[open + 1..].split(['·', '•']).map(str::trim).collect();
    let interrupt = segments.contains(&"esc to interrupt");
    let tokens = segments.iter().find_map(|segment| parse_tokens(segment));
    if !interrupt && tokens.is_none() {
        return None;
    }
    let timer = segments.first().and_then(|segment| parse_elapsed(segment));
    if timer.is_none() && !interrupt {
        return None;
    }
    let scope = if matches!(glyph, '◆' | '◇' | '◈') {
        "step"
    } else {
        "turn"
    };
    Some((timer, tokens, scope))
}

/// Strip the first row of a queued item to its text and bound it.
fn preview(text: &str) -> String {
    text.trim().chars().take(PREVIEW_CHARS).collect()
}

/// One queued-input block as drawn: its rows (`start..end`, heading, items, wrapped rows
/// and any edit hint), the first row of each item it draws, and whether that is every item.
/// A Muse heading with no item row proves one or more and draws none, so it is not exact.
struct QueueBlock {
    start: usize,
    end: usize,
    kind: HarnessQueue,
    previews: Vec<String>,
    exact: bool,
}

impl QueueBlock {
    /// Inputs this block proves: its drawn items, or one for a heading standing alone.
    fn queued(&self) -> usize {
        if self.exact {
            self.previews.len()
        } else {
            1
        }
    }
}

/// Every queued-input block in `lines`, in screen order: the one parser [`read_screen`] and
/// [`without_queue`] share, so what is counted is exactly what is masked (#3046). Codex items
/// open with `↳` under their heading and their wrapped rows, the `…` that elides an item's
/// rest and the edit hint are indented under them; the block is those contiguous indented
/// rows, and an item below its edit hint is no item of it. Muse draws an item as a `├` row
/// or a last `└` row, as its verified editor reader accepts them
/// (`client::muse_editor::muse_verified_process_prompt_queued_count`), with indented wrapped
/// rows under an item and blank rows only between block rows. A Codex heading drawing no item
/// is a block to mask and proves no input.
fn queue_blocks(lines: &[&str]) -> Vec<QueueBlock> {
    let mut blocks = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim_end();
        let heading = line
            .strip_prefix("• ")
            .unwrap_or(line)
            .trim()
            .to_ascii_lowercase();
        let codex = match heading.as_str() {
            "queued follow-up inputs" | "messages to be submitted at end of turn" => {
                Some(HarnessQueue::CodexEndOfTurn)
            }
            "messages to be submitted after next tool call" => {
                Some(HarnessQueue::CodexNextToolCall)
            }
            _ => None,
        };
        if let Some(kind) = codex {
            let start = index;
            let mut previews = Vec::new();
            let mut hinted = false;
            index += 1;
            while index < lines.len() {
                let row = lines[index];
                if row.trim().is_empty() || !row.starts_with(' ') {
                    break;
                }
                if row.trim().contains("edit last queued message") {
                    hinted = true;
                } else if !hinted {
                    if let Some(text) = row.trim().strip_prefix('↳') {
                        previews.push(preview(text));
                    }
                }
                index += 1;
            }
            blocks.push(QueueBlock {
                start,
                end: index,
                kind,
                previews,
                exact: true,
            });
            continue;
        }
        if line.starts_with("◆ Queued input") {
            let start = index;
            let mut previews = Vec::new();
            // Blank rows join the block only when a block row follows them, so a blank
            // under the block stays the screen's own.
            let mut end = index + 1;
            index += 1;
            while index < lines.len() {
                let row = lines[index];
                let trimmed = row.trim();
                if trimmed.is_empty() {
                    index += 1;
                    continue;
                }
                if let Some(text) = trimmed
                    .strip_prefix('├')
                    .or_else(|| trimmed.strip_prefix('└'))
                {
                    previews.push(preview(text));
                } else if previews.is_empty() || !row.starts_with(char::is_whitespace) {
                    break;
                }
                index += 1;
                end = index;
            }
            index = end;
            let exact = !previews.is_empty();
            blocks.push(QueueBlock {
                start,
                end,
                kind: HarnessQueue::MuseQueued,
                previews,
                exact,
            });
            continue;
        }
        index += 1;
    }
    blocks
}

/// The blocks `lines` proves are current: one that proves input and ends in the bottom
/// [`TURN_WINDOW_ROWS`] rows, and one standing directly above a current block with only
/// blank rows between them (Codex's two queues, each taller than the window). An old block
/// with ordinary output under it is never revived, however much of the screen was read.
fn current_blocks<'a>(lines: &[&str], blocks: &'a [QueueBlock]) -> Vec<&'a QueueBlock> {
    let window = lines.len().saturating_sub(TURN_WINDOW_ROWS);
    let mut current: Vec<&QueueBlock> = Vec::new();
    for block in blocks.iter().rev().filter(|block| block.queued() > 0) {
        let ends_in_window = block.end > window;
        let above_current = current.last().is_some_and(|next: &&QueueBlock| {
            block.end <= next.start
                && lines[block.end..next.start]
                    .iter()
                    .all(|row| row.trim().is_empty())
        });
        if ends_in_window || above_current {
            current.push(block);
        }
    }
    current.reverse();
    current
}

/// Read the running turn and the queued inputs from the bottom of `screen`. Blocks are
/// parsed over the whole read and kept only while current ([`current_blocks`]), and the
/// running row is searched in the bottom [`TURN_WINDOW_ROWS`] rows those blocks do not
/// take, so a tall queue neither vanishes nor hides the turn above it (#3046). Callers
/// read 200 lines; a block cut off by the read itself is only what was read.
/// Read the running turn and queued inputs for a known `harness` when available.
/// For `agy`, inspects only agy's composer footer and the contiguous queued block directly
/// above the composer — never scanning arbitrary transcript rows and never applying agy rules
/// to Claude, Codex, or Muse screens.
#[must_use]
pub fn read_screen_for(harness: Option<&str>, screen: &str) -> ScreenTurn {
    if harness == Some("agy") {
        return read_agy_screen(screen);
    }
    if harness.is_some() {
        return read_screen_non_agy(screen);
    }
    read_screen(screen)
}

fn read_agy_screen(screen: &str) -> ScreenTurn {
    let mut turn = ScreenTurn::default();
    let Some(view) = crate::submission::composer_view("agy", screen) else {
        return turn;
    };
    let queued_rows = crate::harness::agy::trailing_queued_rows(&view);
    let footer_queue_hint = view
        .footer
        .lines()
        .any(|line| line.contains("Press up to edit queued messages"));
    turn.running = crate::harness::agy::footer_running(&view) || !queued_rows.is_empty();
    if !queued_rows.is_empty() {
        turn.queued = queued_rows.len();
        turn.queued_exact = true;
        turn.queued_preview = queued_rows.iter().map(|s| preview(s)).collect();
        turn.queue = Some(HarnessQueue::ClaudeQueued);
    } else if footer_queue_hint {
        turn.queued = 1;
        turn.queued_exact = false;
        turn.queue = Some(HarnessQueue::ClaudeQueued);
    }
    turn
}

fn read_screen_non_agy(screen: &str) -> ScreenTurn {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.len().saturating_sub(TURN_WINDOW_ROWS);
    let window = &lines[start..];
    let blocks = queue_blocks(&lines);
    let current = current_blocks(&lines, &blocks);
    let mut turn = ScreenTurn::default();
    let unqueued: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            !current
                .iter()
                .any(|block| (block.start..block.end).contains(index))
        })
        .map(|(_, line)| *line)
        .collect();
    let searched = &unqueued[unqueued.len().saturating_sub(TURN_WINDOW_ROWS)..];
    if let Some((timer, tokens, scope)) = searched.iter().rev().find_map(|line| running_row(line)) {
        turn.running = true;
        turn.timer_seconds = timer;
        turn.timer_scope = timer.map(|_| scope);
        turn.tokens = tokens;
    } else {
        // Claude Code says `esc to interrupt` in the footer under its input box while a turn
        // runs, also when its running row is out of view (a view scrolled up).
        // Pi draws neither: its `Working` rule above the composer is the
        // only running-turn row it has (#3126 agentctl-pi-driver).
        turn.running = window[window.len().saturating_sub(FOOTER_ROWS)..]
            .iter()
            .any(|line| {
                crate::harness::pi::working_rule(line)
                    || line
                        .split(['·', '(', ')'])
                        .any(|segment| segment.trim() == "esc to interrupt")
            });
    }
    let mut queues: Vec<HarnessQueue> = Vec::new();
    for block in &current {
        turn.queued += block.queued();
        turn.queued_preview.extend(block.previews.iter().cloned());
        queues.push(block.kind);
    }
    turn.queued_exact = !current.is_empty() && current.iter().all(|block| block.exact);
    // Claude Code shows only a hint in its empty input box while messages wait: one or more.
    if window
        .iter()
        .any(|line| line.contains("Press up to edit queued messages"))
    {
        if turn.queued == 0 {
            turn.queued = 1;
            turn.queued_exact = false;
        }
        queues.push(HarnessQueue::ClaudeQueued);
    }
    turn.queue = queues
        .iter()
        .copied()
        .find(|queue| queue.waits_for_turn_end())
        .or_else(|| queues.first().copied());
    turn
}

/// Read the running turn and queued inputs from the bottom of `screen` without a known harness.
/// Does not infer agy rules; callers with a known harness should use [`read_screen_for`].
#[must_use]
pub fn read_screen(screen: &str) -> ScreenTurn {
    read_screen_non_agy(screen)
}

/// The queued UI inputs an exit would silently drop (#2045
/// agentctl-muse-phantom-background-send): each one's first row as the
/// screen shows it, or one placeholder naming the count when the harness
/// (Claude Code's hint, a Muse heading alone) proves queued messages without
/// showing their text.
/// Empty when the screen shows no queued-input block.
#[must_use]
pub fn queued_ui_entries(screen: &str) -> Vec<String> {
    let turn = read_screen(screen);
    if turn.queued == 0 {
        return Vec::new();
    }
    if !turn.queued_preview.is_empty() {
        return turn.queued_preview;
    }
    vec![format!(
        "{} queued message(s) whose text the harness does not show on screen",
        turn.queued
    )]
}

/// Whether the screen shows a turn running: a running-turn row, or `esc to interrupt` as a
/// `·`-separated or parenthesized segment of a row near the bottom (Claude Code's footer). Used
/// where Herdr's own status cannot be trusted.
#[must_use]
pub fn screen_running(screen: &str) -> bool {
    read_screen(screen).running
}

/// A screen with the running-turn row reduced to what is progress, for telling a screen that
/// changed from one whose only change is the harness animating its running row: the elapsed
/// timer, the spinner glyph (Codex alternates `•` and `◦`, Claude Code cycles several frames) and
/// Claude Code's rotating verb are all dropped. The token counter is kept: tokens moving is the
/// model streaming, which is progress.
#[must_use]
pub fn without_timer(screen: &str) -> String {
    let mut out = String::with_capacity(screen.len());
    for line in screen.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        match running_row(body) {
            Some((_, tokens, _)) => {
                out.push_str("<running turn");
                if let Some(tokens) = tokens {
                    out.push_str(&format!(" {tokens} tokens"));
                }
                out.push('>');
                out.push_str(&line[body.len()..]);
            }
            None => out.push_str(line),
        }
    }
    out
}

/// Composer placeholders and hints that are not a draft ([`crate::harness::composer_placeholders`]).
use crate::harness::composer_placeholders;

/// The text waiting in the harness's input box, when it holds a draft: the last row that opens
/// with a composer marker (`»` or `›` for Codex, `❯` for Claude Code and Muse) and its indented
/// continuation rows. After Escape interrupts a Codex turn, Codex moves its queued follow-up
/// inputs into this box, where Enter submits them all. Pi draws no prompt glyph, so a screen
/// with no marker falls back to its ruled composer (#3126 agentctl-pi-driver): the urgent
/// interrupt must see that draft before it presses Escape over it.
/// Solid (non-dim) text inside agy's framed `>` composer. Dim/faint placeholder text is
/// already stripped into `composer_solid` by `render_screen`; any solid text that remains is
/// real user input and is never discarded by string matching.
fn agy_composer_draft(screen: &str) -> Option<String> {
    let view = crate::submission::composer_view("agy", screen)?;
    let text = view.composer_solid.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn pi_composer_draft(screen: &str) -> Option<String> {
    let view = crate::submission::composer_view("pi", screen)?;
    let text = view.composer_solid.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Typed draft in the composer for a known `harness` when available.
/// Uses harness-specific draft parsing so an empty `agy` `>` composer is never misread as Pi
/// and a real lone `>` draft in Pi is never stripped by `agy`.
#[must_use]
pub fn composer_draft_for(harness: Option<&str>, screen: &str) -> Option<String> {
    match harness {
        Some("agy") => agy_composer_draft(screen),
        Some("pi") => pi_composer_draft(screen),
        _ => composer_draft(screen),
    }
}

/// Typed draft currently sitting in the composer, or `None` when empty or holding a placeholder.
#[must_use]
pub fn composer_draft(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.len().saturating_sub(TURN_WINDOW_ROWS);
    let Some(index) = lines[start..]
        .iter()
        .rposition(|line| line.starts_with(['»', '›', '❯']))
        .map(|index| start + index)
    else {
        return pi_composer_draft(screen);
    };
    let first = lines[index]
        .trim_start_matches(['»', '›', '❯'])
        .trim_matches([' ', '\u{a0}']);
    let mut text = vec![first.to_owned()];
    for line in &lines[index + 1..] {
        if line.trim().is_empty() || !line.starts_with(' ') || line.trim().starts_with('─') {
            break;
        }
        text.push(line.trim().to_owned());
    }
    let text = text.join("\n").trim().to_owned();
    // A Muse ghost hint is exactly one hint and nothing else (#1773); a longer
    // draft that merely starts with a hint's words is still a draft.
    (!text.is_empty()
        && !crate::harness::codex::only_placeholder_and_braille(&text)
        && !crate::client::is_muse_hint_text(&text)
        && !composer_placeholders()
            .iter()
            .any(|hint| text.starts_with(hint)))
    .then_some(text)
}

/// The agentctl queue's view of the same agent. Every count is of items the scan proved
/// (#3046 turn-state-state-failures): a damaged lane or item, an identifier in several
/// phases, unreadable set-aside evidence and a read cap stand in `errors`, never in a
/// count and never as absence.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Backlog {
    /// Proved prompts waiting to be typed (`inbox/`, `inbox.v2/`) or crossing the injection
    /// barrier (`inflight/`), cancelled and expired ones among them.
    pub waiting: usize,
    /// Seconds since the oldest of them was queued.
    pub oldest_waiting_seconds: Option<f64>,
    /// Proved prompts agentctl typed into the pane that were queued after the running turn
    /// began: input the harness took while busy.
    pub sent_during_turn: usize,
    /// Seconds since the oldest of those was queued.
    pub oldest_sent_during_turn_seconds: Option<f64>,
    /// How many waiting prompts are marked urgent ([`urgent`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub urgent: usize,
    /// How many proved prompts waiting to be typed a drain would still type: neither
    /// cancelled nor past their `not_after`, with the evidence for both read.
    #[serde(skip_serializing_if = "is_zero")]
    pub deliverable: usize,
    /// What the scan could not prove, bounded and one line each, in scan order; absent
    /// when the scan is complete. A missing queue or lane alone is empty, not an error.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    /// Queue errors past the named bound.
    #[serde(skip_serializing_if = "is_zero")]
    pub errors_omitted: usize,
}

impl Backlog {
    /// One clause naming an incomplete scan, or `None` when it proved everything it
    /// counted: the first error, and how many more stand beside it in `errors`.
    pub(crate) fn incomplete_clause(&self) -> Option<String> {
        let first = self.errors.first()?;
        let more = self.errors.len() - 1 + self.errors_omitted;
        Some(if more == 0 {
            format!("queue scan incomplete: {first}")
        } else {
            format!("queue scan incomplete: {first} (and {more} more queue error(s))")
        })
    }

    /// [`Self::incomplete_clause`] as a `; ` suffix, or nothing when complete, for a
    /// finding that already fires for its own reason.
    pub(crate) fn incomplete_suffix(&self) -> String {
        self.incomplete_clause()
            .map(|clause| format!("; {clause}"))
            .unwrap_or_default()
    }

    /// Name one thing the scan could not prove, once, bounded and on one line: a file
    /// name can hold a newline or a direction control, and a notice is one line.
    fn error(&mut self, error: String) {
        let mut line = String::new();
        for character in error.chars() {
            if character.is_control() || agent_queue::text::is_direction_control(character) {
                line.push_str(&format!("\\u{{{:x}}}", u32::from(character)));
            } else {
                line.push(character);
            }
        }
        if line.chars().count() > QUEUE_ERROR_CHARS {
            line = line.chars().take(QUEUE_ERROR_CHARS - 1).collect();
            line.push('\u{2026}');
        }
        if self.errors.contains(&line) {
            return;
        }
        if self.errors.len() < QUEUE_ERROR_LIMIT {
            self.errors.push(line);
        } else {
            self.errors_omitted += 1;
        }
    }
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Whether a prompt is marked urgent (#574 harness-adapters): its first line holds `urgent`
/// (any case) written as a marker, `URGENT:`, `urgent:`, `(urgent)` or `[urgent]` with its
/// brackets matching, and not negated in its clause (`not urgent:`, `non-urgent:`,
/// `isn't urgent:`, `never urgent:`, `not really urgent:` and `no longer urgent:` are not;
/// a negation in an earlier clause, as in `not stale, urgent:`, is no negation of this
/// one). The watcher interrupts a stuck turn sooner for urgent input, so a negated marker
/// must not shorten its wait (#3046).
#[must_use]
pub fn urgent(text: &str) -> bool {
    const NEGATIONS: [&str; 19] = [
        "not",
        "non",
        "no",
        "never",
        "un",
        "neither",
        "nor",
        "hardly",
        "isn't",
        "isnt",
        "isn\u{2019}t",
        "ain't",
        "aint",
        "wasn't",
        "wasnt",
        "aren't",
        "arent",
        "weren't",
        "werent",
    ];
    let line = text.lines().next().unwrap_or_default().to_ascii_lowercase();
    line.match_indices("urgent").any(|(at, word)| {
        let before = &line[..at];
        let after = &line[at + word.len()..];
        let bracketed = (before.ends_with('(') && after.starts_with(')'))
            || (before.ends_with('[') && after.starts_with(']'));
        let marker = bracketed || after.starts_with(':');
        let starts_word = before.chars().last().is_none_or(|c| !c.is_alphanumeric());
        // The clause the marker stands in: a sender header's colon, a comma or a spaced
        // dash ends the clause before it, while the hyphen of `non-urgent` does not.
        let clause = before
            .trim_end_matches(['(', '['])
            .rsplit([',', ';', ':', '\u{2014}', '\u{2013}'])
            .next()
            .unwrap_or_default();
        let clause = clause.rsplit(" - ").next().unwrap_or(clause);
        let words: Vec<&str> = clause
            .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}'))
            .filter(|word| !word.is_empty())
            .collect();
        let negated = words
            .iter()
            .rev()
            .take(4)
            .any(|word| NEGATIONS.contains(word));
        marker && starts_word && !negated
    })
}

/// Rows, at the bottom of the masked screen, that [`quiet_rows`] keeps.
pub const QUIET_ROWS: usize = 24;

/// What of `screen` shows progress, for telling a still agent from a moving one (#574
/// harness-adapters): the screen without its running-turn timer ([`without_timer`]) and without
/// any queued-input block ([`without_queue`]), trailing blank rows dropped, cut to its bottom
/// [`QUIET_ROWS`] rows. New output always reaches the bottom; a queued block that grows, or rows
/// that scroll off the top of a read, do not change it. The watcher and the interrupt it sends
/// compute it from the same kind of read, so the interrupt can refuse a screen that moved.
#[must_use]
pub fn quiet_rows(screen: &str) -> String {
    let masked = without_queue(&without_timer(screen));
    let lines: Vec<&str> = masked.lines().collect();
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |index| index + 1);
    lines[end.saturating_sub(QUIET_ROWS)..end].join("\n")
}

/// `screen` without the rows of any queued-input block (Codex's held messages, their
/// wrapped rows and their edit hint, Muse's `◆ Queued input` items and their wrapped
/// rows, Claude Code's queued-message hint), so input sent to a stuck agent does not read
/// as the agent making progress. The blocks are [`read_screen`]'s own parser's, current
/// or old, so a queue that grows by a wrapped item changes no quiet row (#3046).
#[must_use]
pub fn without_queue(screen: &str) -> String {
    let lines: Vec<&str> = screen.lines().collect();
    let blocks = queue_blocks(&lines);
    lines
        .iter()
        .enumerate()
        .filter(|(index, line)| {
            !blocks
                .iter()
                .any(|block| (block.start..block.end).contains(index))
                && !line.contains("Press up to edit queued messages")
        })
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The lanes one enumeration saw, sorted by name in each, and what it could not list.
struct Enumeration {
    lanes: Vec<(&'static str, Vec<PathBuf>)>,
    errors: Vec<String>,
}

/// The `*.json` names in one lane, sorted, as the queue's own path reader selects
/// them for a drain, with a non-UTF-8 `.json` name named beside them instead of passed
/// over: no drain can see such an item, so a scan that hid it would call the queue
/// complete. A missing lane is empty; a link, a file or a lane that cannot be listed is
/// an error, and the other lanes still read.
fn lane_paths(queue: &Path, name: &'static str, errors: &mut Vec<String>) -> Vec<PathBuf> {
    let directory = queue.join(name);
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            errors.push(format!(
                "queue lane {} is not a directory; a link is never followed",
                directory.display()
            ));
            return Vec::new();
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            errors.push(format!(
                "cannot inspect queue lane {}: {error}",
                directory.display()
            ));
            return Vec::new();
        }
    }
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(format!(
                "cannot list queue lane {}: {error}",
                directory.display()
            ));
            return Vec::new();
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(format!(
                    "cannot read an entry of queue lane {}: {error}",
                    directory.display()
                ));
                continue;
            }
        };
        if !entry.file_name().as_bytes().ends_with(b".json") {
            continue;
        }
        if entry.file_name().to_str().is_none() {
            errors.push(format!(
                "queue item {}/{} has a non-UTF-8 .json name no drain can see",
                directory.display(),
                entry.file_name().to_string_lossy()
            ));
            continue;
        }
        paths.push(entry.path());
    }
    paths.sort();
    paths
}

fn enumerate(queue: &Path) -> Enumeration {
    let mut errors = Vec::new();
    // Processed names stand in every scan, turn start or not: a pending copy of a
    // processed identifier is a duplicate a Muse step timer must not hide. Only a
    // turn start stats or reads them.
    let lanes = ["inbox", "inbox.v2", "inflight", "processed"]
        .into_iter()
        .map(|name| (name, lane_paths(queue, name, &mut errors)))
        .collect();
    Enumeration { lanes, errors }
}

/// Identifiers standing in several enumerated phases, with those phases. A copy in
/// `cancelled/` is not one: the queue's set-aside rule already retires the pending copy.
fn duplicate_ids(lanes: &[(&'static str, Vec<PathBuf>)]) -> BTreeMap<String, Vec<&'static str>> {
    let mut phases: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
    for (name, paths) in lanes {
        for path in paths {
            if let Ok(id) = agent_queue::queue::message_id_from_path(path) {
                phases.entry(id).or_default().push(name);
            }
        }
    }
    phases.retain(|_, names| names.len() > 1);
    phases
}

/// `look`, looked at again a few times while a drain rename can explain an identifier in
/// several phases: a scan that lists `inbox/` before the rename and `inflight/` after it
/// sees one item twice. What still stands after the bound is the answer, so a genuinely
/// duplicated identifier is still named.
fn settled_enumeration(mut look: impl FnMut() -> Enumeration) -> Enumeration {
    let mut enumeration = look();
    for _ in 0..SETTLED_LOOKS {
        if duplicate_ids(&enumeration.lanes).is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        enumeration = look();
    }
    enumeration
}

/// The set-aside evidence a pending item is judged against: `cancel/` tombstones and a
/// copy already in `cancelled/`. `set_aside_reason` reads a failed inspection as no
/// evidence, which is the drain's own exposure; a scan must not call an item deliverable
/// on evidence it could not inspect, so each directory is proved a directory or missing
/// once, and each item's two entries are inspected before that rule is asked (#3046).
struct Evidence {
    usable: BTreeMap<&'static str, bool>,
    named: BTreeSet<&'static str>,
}

impl Evidence {
    fn new(queue: &Path, result: &mut Backlog) -> Self {
        let mut usable = BTreeMap::new();
        for name in ["cancelled", "cancel"] {
            let directory = queue.join(name);
            let ok = match fs::symlink_metadata(&directory) {
                Ok(metadata) if metadata.file_type().is_dir() => true,
                Ok(_) => {
                    result.error(format!(
                        "queue {name} evidence {} is not a directory; a link is never followed",
                        directory.display()
                    ));
                    false
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                Err(error) => {
                    result.error(format!(
                        "cannot inspect queue {name} evidence {}: {error}",
                        directory.display()
                    ));
                    false
                }
            };
            usable.insert(name, ok);
        }
        Self {
            usable,
            named: BTreeSet::new(),
        }
    }

    /// Whether both entries for `id` could be inspected, naming a sealed directory once
    /// however many items it leaves unproved.
    fn readable(
        &mut self,
        directories: &agent_queue::queue::QueueDirectories,
        id: &str,
        result: &mut Backlog,
    ) -> bool {
        let mut readable = true;
        for (name, directory) in [
            ("cancelled", &directories.cancelled),
            ("cancel", &directories.cancel),
        ] {
            if !self.usable[name] {
                readable = false;
                continue;
            }
            if let Err(error) = fs::symlink_metadata(directory.join(format!("{id}.json"))) {
                if error.kind() != io::ErrorKind::NotFound {
                    if self.named.insert(name) {
                        result.error(format!(
                            "cannot inspect queue {name} evidence in {}: {error}",
                            directory.display()
                        ));
                    }
                    readable = false;
                }
            }
        }
        readable
    }
}

/// One item's file time, `None` for a time before the epoch, or why it cannot be
/// inspected. A link is inspected as itself; the item reader refuses it.
fn item_modified(path: &Path) -> Result<Option<f64>, io::Error> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|age| age.as_secs_f64()))
}

/// One proved item, or `None` for an item that moved away while it was read (a drain
/// rename is no damage) or one the drain's own reader refuses, named in `result`: a
/// regular file owned by the caller, never a link or a pipe, a JSON object with a
/// nonempty string text and valid delivery attempts. A blank text no drain may type is
/// damage too, unless a stranded paste is already in the pane, as the drain judges it;
/// an untypable raw slash command and a text too large for one typed prompt stay the
/// drain's own filing, since a headless queue takes the second.
fn read_item(path: &Path, id: &str, result: &mut Backlog) -> Option<Map<String, Value>> {
    let document = match agent_queue::queue::load_message(path) {
        Ok(document) => document,
        Err(error) => {
            if fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                return None;
            }
            result.error(error.to_string());
            return None;
        }
    };
    if let Err(error) = agent_queue::queue::delivery_attempts(&document, path) {
        result.error(error.to_string());
        return None;
    }
    let text = document
        .get("text")
        .and_then(Value::as_str)
        .expect("the item reader proved a string text");
    if !document.contains_key("stranded_at") {
        if let Some(reason) = crate::agent::stored_undeliverable(text, Some(id), None) {
            result.error(format!(
                "queued message {} can never be typed: {reason}",
                path.display()
            ));
            return None;
        }
    }
    Some(document)
}

/// When an item was queued: a usable numeric `queued_at`, else its file time. An absent
/// or text `queued_at` is a shape the queue order documents, so the file time
/// stands for it quietly; a negative, uncountable or non-numeric one is named and the
/// file time used, and a future time simply reads age zero at the caller. `None`, named,
/// when neither time can place the item.
fn queued_time(
    document: &Map<String, Value>,
    modified: Option<f64>,
    path: &Path,
    result: &mut Backlog,
) -> Option<f64> {
    let damaged = match document.get("queued_at") {
        None | Some(Value::String(_)) => false,
        Some(value) => match value.as_f64() {
            Some(at) if at.is_finite() && at >= 0.0 => return Some(at),
            _ => true,
        },
    };
    if modified.is_none() {
        result.error(format!(
            "queued message {} has no usable queued or file time",
            path.display()
        ));
    } else if damaged {
        result.error(format!(
            "queued message {} has no usable queued_at; its file time is used",
            path.display()
        ));
    }
    modified
}

fn oldest(oldest: &mut Option<f64>, now: f64, at: f64) {
    let age = (now - at).max(0.0);
    *oldest = Some(oldest.map_or(age, |old| old.max(age)));
}

/// Read the agentctl queue at `queue` as of `now`; `turn_start` (Unix seconds) selects the
/// processed prompts queued during the running turn. A queue that does not exist is empty,
/// and so is a lane that does not; everything else the scan cannot prove is named in
/// [`Backlog::errors`] beside the items it did (#3046).
///
/// No lock is taken, so a watcher never holds up a drain: an item that disappears between
/// listing and reading is a move, and an identifier in several phases is looked at again
/// under a bound while a rename can explain it, then named with none of its copies
/// counted. Names are enumerated and sorted before any read, at most
/// [`QUEUE_SCAN_LIMIT`] items a lane are read, and processed items are put through their
/// file-time filter before that cap, so old names cannot crowd out this turn's.
/// Processed names are enumerated for duplicates even with no turn start; only a turn
/// start stats or reads them. One prompt file is read whole, as the drain reads it:
/// prompts have no bounded writer.
#[must_use]
pub fn backlog(queue: &Path, now: f64, turn_start: Option<f64>) -> Backlog {
    let mut result = Backlog::default();
    match fs::symlink_metadata(queue) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            result.error(format!(
                "queue directory {} is not a directory; a link is never followed",
                queue.display()
            ));
            return result;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return result,
        Err(error) => {
            result.error(format!(
                "cannot inspect queue directory {}: {error}",
                queue.display()
            ));
            return result;
        }
    }
    let enumeration = settled_enumeration(|| enumerate(queue));
    for error in enumeration.errors {
        result.error(error);
    }
    let duplicates = duplicate_ids(&enumeration.lanes);
    for (id, phases) in &duplicates {
        result.error(format!(
            "queue item {id:?} exists in multiple queue phases ({}); none of its copies is counted",
            phases.join(", ")
        ));
    }
    let directories = agent_queue::queue::QueueDirectories::new(queue);
    let mut evidence = Evidence::new(queue, &mut result);
    let now_millis = (now * 1000.0).max(0.0) as u64;
    for (lane, paths) in &enumeration.lanes {
        let eligible: Vec<&PathBuf> = paths
            .iter()
            .filter(|path| {
                agent_queue::queue::message_id_from_path(path)
                    .is_ok_and(|id| !duplicates.contains_key(&id))
            })
            .collect();
        if *lane == "processed" {
            let Some(start) = turn_start else { continue };
            // A prompt file is written once, when it is queued, and only renamed after
            // that, so an older file cannot hold a prompt queued during this turn. A
            // clock step or a restored file can still hide one; the filter is what keeps
            // a long processed lane readable every pass.
            let mut relevant: Vec<(&PathBuf, Option<f64>)> = Vec::new();
            for path in eligible {
                match item_modified(path) {
                    Ok(modified) => {
                        if !modified.is_some_and(|modified| modified + 1.0 < start) {
                            relevant.push((path, modified));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => result.error(format!(
                        "cannot inspect queue item {}: {error}",
                        path.display()
                    )),
                }
            }
            if relevant.len() > QUEUE_SCAN_LIMIT {
                result.error(format!(
                    "queue lane {} holds {} items this turn may have typed; only the first {} by name were read",
                    queue.join(lane).display(),
                    relevant.len(),
                    QUEUE_SCAN_LIMIT
                ));
                relevant.truncate(QUEUE_SCAN_LIMIT);
            }
            for (path, modified) in relevant {
                let id = agent_queue::queue::message_id_from_path(path)
                    .expect("an enumerated .json name has an identifier");
                let Some(document) = read_item(path, &id, &mut result) else {
                    continue;
                };
                if let Some(at) = queued_time(&document, modified, path, &mut result) {
                    if at >= start {
                        result.sent_during_turn += 1;
                        oldest(&mut result.oldest_sent_during_turn_seconds, now, at);
                    }
                }
            }
            continue;
        }
        if eligible.len() > QUEUE_SCAN_LIMIT {
            result.error(format!(
                "queue lane {} holds {} items; only the first {} by name were read",
                queue.join(lane).display(),
                eligible.len(),
                QUEUE_SCAN_LIMIT
            ));
        }
        for path in eligible.into_iter().take(QUEUE_SCAN_LIMIT) {
            let modified = match item_modified(path) {
                Ok(modified) => modified,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    result.error(format!(
                        "cannot inspect queue item {}: {error}",
                        path.display()
                    ));
                    continue;
                }
            };
            let id = agent_queue::queue::message_id_from_path(path)
                .expect("an enumerated .json name has an identifier");
            let Some(document) = read_item(path, &id, &mut result) else {
                continue;
            };
            result.waiting += 1;
            if let Some(at) = queued_time(&document, modified, path, &mut result) {
                oldest(&mut result.oldest_waiting_seconds, now, at);
            }
            if *lane != "inflight"
                && evidence.readable(&directories, &id, &mut result)
                && agent_queue::queue::set_aside_reason(&directories, &id, &document, now_millis)
                    .is_none()
            {
                result.deliverable += 1;
                if document
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(urgent)
                {
                    result.urgent += 1;
                }
            }
        }
    }
    result
}

/// An age for a one-line notice: `46 h 54 m`, `2 h 5 m`, `40 min`, `45 s`. A time that
/// is not a finite, countable age is `unknown`, never a saturated hour count (#3046).
#[must_use]
pub fn format_age(seconds: f64) -> String {
    if !seconds.is_finite() || seconds >= 18_446_744_073_709_551_616.0 {
        return "unknown".to_owned();
    }
    let seconds = seconds.max(0.0) as u64;
    if seconds >= 3_600 {
        format!("{} h {} m", seconds / 3_600, seconds % 3_600 / 60)
    } else if seconds >= 60 {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

/// The turn's age in seconds: the screen's turn timer when it shows one, else `fallback` (such
/// as how long a watcher has seen the agent working).
#[must_use]
pub fn turn_age(screen: &ScreenTurn, fallback: Option<f64>) -> Option<f64> {
    match (screen.timer_scope, screen.timer_seconds) {
        (Some("turn"), Some(seconds)) => Some(seconds as f64),
        _ => fallback,
    }
}

/// How many messages sent to the agent are known not to have reached the model: the queued
/// items on screen, or, for a queue that waits for the turn to end, every prompt agentctl typed
/// during the turn when that is more (Codex merges consecutive inputs into one item).
#[must_use]
pub fn undelivered(screen: &ScreenTurn, backlog: &Backlog) -> usize {
    let typed = if screen.queue.is_some_and(HarnessQueue::waits_for_turn_end) {
        backlog.sent_during_turn
    } else {
        0
    };
    screen.queued.max(typed) + backlog.waiting
}

/// One line saying what holds the agent's input, or `None` when nothing waits and the
/// queue scan proved it. An incomplete scan is said even when every proved count is
/// zero, so damage never reads as a quiet queue (#3046).
#[must_use]
pub fn summary(screen: &ScreenTurn, backlog: &Backlog, age: Option<f64>) -> Option<String> {
    if screen.queued == 0 && backlog.waiting == 0 && backlog.errors.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(age) = age.filter(|_| screen.running) {
        parts.push(format!("inside one turn for {}", format_age(age)));
    }
    if screen.queued > 0 {
        let count = if screen.queued_exact {
            screen.queued.to_string()
        } else {
            format!("{}+", screen.queued)
        };
        let place = screen
            .queue
            .map_or("in the harness", HarnessQueue::describe);
        parts.push(format!(
            "{count} input{} queued {place}",
            if screen.queued == 1 && screen.queued_exact {
                ""
            } else {
                "s"
            }
        ));
        if screen.queue.is_some_and(HarnessQueue::waits_for_turn_end)
            && backlog.sent_during_turn > 0
        {
            parts.push(format!(
                "{} message{} typed during this turn, the oldest {} ago",
                backlog.sent_during_turn,
                if backlog.sent_during_turn == 1 {
                    ""
                } else {
                    "s"
                },
                backlog
                    .oldest_sent_during_turn_seconds
                    .map_or_else(|| "unknown".to_owned(), format_age)
            ));
        }
    }
    if backlog.waiting > 0 {
        parts.push(format!(
            "{} prompt{} waiting in agentctl's queue, the oldest {} old",
            backlog.waiting,
            if backlog.waiting == 1 { "" } else { "s" },
            backlog
                .oldest_waiting_seconds
                .map_or_else(|| "unknown".to_owned(), format_age)
        ));
    }
    if let Some(incomplete) = backlog.incomplete_clause() {
        parts.push(incomplete);
    }
    Some(parts.join("; "))
}

/// The `turn` object `agentctl status` and `list` add for an interactive agent, or `None` when
/// the screen shows neither a running turn nor queued input. (A prompt waiting only in
/// agentctl's queue already shows in `status` as `pending` or `inflight`, and queue
/// damage beside an idle screen makes no turn.) An incomplete queue scan stands in
/// `queue_errors`, with `queue_errors_omitted` past their bound, and in the summary.
#[must_use]
pub fn turn_document(screen: &ScreenTurn, backlog: &Backlog) -> Option<Value> {
    if !screen.running && screen.queued == 0 {
        return None;
    }
    let age = turn_age(screen, None);
    let oldest_queued =
        if screen.queued > 0 && screen.queue.is_some_and(HarnessQueue::waits_for_turn_end) {
            backlog.oldest_sent_during_turn_seconds
        } else {
            None
        };
    let mut document = json!({
        "running": screen.running,
        "age_seconds": age,
        "timer_seconds": screen.timer_seconds,
        "timer_scope": screen.timer_scope,
        "tokens": screen.tokens,
        "harness_queued": screen.queued,
        "harness_queued_exact": screen.queued_exact,
        "harness_queue": screen.queue,
        "harness_queued_oldest_seconds": oldest_queued,
        "harness_queued_preview": screen.queued_preview,
        "sent_during_turn": backlog.sent_during_turn,
        "agentctl_waiting": backlog.waiting,
        "agentctl_oldest_waiting_seconds": backlog.oldest_waiting_seconds,
        "undelivered": undelivered(screen, backlog),
        "summary": summary(screen, backlog, age),
    });
    if !backlog.errors.is_empty() {
        document["queue_errors"] = json!(backlog.errors);
        if backlog.errors_omitted > 0 {
            document["queue_errors_omitted"] = json!(backlog.errors_omitted);
        }
    }
    Some(document)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Captured Codex screens, redacted; see testdata/harness-turns/README.md.
    const CODEX_LONG: &str = include_str!("../testdata/harness-turns/codex-long-turn-queued.txt");
    const CODEX_QUEUED: &str = include_str!("../testdata/harness-turns/codex-working-queued.txt");
    const CODEX_INTERRUPTED: &str =
        include_str!("../testdata/harness-turns/codex-interrupted-composer.txt");
    const CODEX_AFTER: &str = include_str!("../testdata/harness-turns/codex-after-interrupt.txt");
    const CLAUDE_QUEUED: &str = include_str!("../testdata/harness-turns/claude-working-queued.txt");
    const MUSE_QUEUED: &str = include_str!("../testdata/muse-busy/muse-working-queued.txt");
    const MUSE_THINKING: &str = include_str!("../testdata/muse-busy/muse-working-thinking.txt");

    #[test]
    fn elapsed_timers_parse_and_anything_else_does_not() {
        assert_eq!(parse_elapsed("46h 54m 14s"), Some(168_854));
        assert_eq!(parse_elapsed("10m 30s"), Some(630));
        assert_eq!(parse_elapsed("8s"), Some(8));
        assert_eq!(parse_elapsed("2d 3h"), Some(183_600));
        for text in ["", "esc to interrupt", "8", "s", "1.5m", "10m thirty"] {
            assert_eq!(parse_elapsed(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_codex_turn_of_46_hours_with_queued_inputs_is_read_from_its_screen() {
        let turn = read_screen(CODEX_LONG);
        assert!(turn.running);
        assert_eq!(turn.timer_seconds, Some(46 * 3600 + 54 * 60 + 14));
        assert_eq!(turn.timer_scope, Some("turn"));
        assert_eq!(turn.queued, 4);
        assert!(turn.queued_exact);
        assert_eq!(turn.queue, Some(HarnessQueue::CodexEndOfTurn));
        assert!(turn.queued_preview[1].starts_with("coordinator: PHASE 2"));
        let backlog = Backlog::default();
        assert_eq!(
            summary(&turn, &backlog, turn_age(&turn, None)).unwrap(),
            "inside one turn for 46 h 54 m; 4 inputs queued in Codex's queued follow-up inputs, submitted only when the turn ends"
        );
    }

    #[test]
    fn wrapped_and_elided_codex_items_count_once_each() {
        let turn = read_screen(CODEX_QUEUED);
        assert_eq!(turn.timer_seconds, Some(2 * 3600 + 40 * 60 + 18));
        assert_eq!(turn.queued, 2);
        assert!(turn.queued_preview[0].starts_with("coordinator DISK, urgent"));
    }

    #[test]
    fn after_the_interrupt_the_queue_is_gone_and_the_new_turn_is_young() {
        let turn = read_screen(CODEX_INTERRUPTED);
        assert!(!turn.running, "Escape ended the turn");
        assert_eq!(turn.queued, 0, "the queued inputs moved into the composer");
        let turn = read_screen(CODEX_AFTER);
        assert_eq!(turn.timer_seconds, Some(630));
        assert_eq!(turn.queued, 0);
        assert_eq!(
            turn_document(&turn, &Backlog::default()).unwrap()["summary"],
            Value::Null
        );
    }

    #[test]
    fn the_restored_queue_is_the_composer_draft_after_an_interrupt() {
        let draft = composer_draft(CODEX_INTERRUPTED).unwrap();
        assert!(draft.starts_with("coordinator: answered"), "{draft}");
        assert_eq!(draft.lines().count(), 3);
        for screen in [
            CODEX_AFTER,
            CODEX_LONG,
            CODEX_QUEUED,
            CLAUDE_QUEUED,
            MUSE_QUEUED,
        ] {
            assert_eq!(composer_draft(screen), None, "{screen}");
        }
        assert_eq!(
            composer_draft("❯ fix the flake\n────\n"),
            Some("fix the flake".to_owned())
        );
    }

    #[test]
    fn a_muse_placeholder_hint_is_not_a_composer_draft() {
        // #1773: the watcher's draft read shares the Muse classifier.
        for hint in [
            "Ask to monitor a running build or log and get pinged on changes",
            "Tab queues or steers while a run is active",
            // The clipboard-less image-paste ghost (#3412): the watcher's draft
            // read must not report the finished pane as holding a draft.
            "Paste an image file path or URL into the prompt",
        ] {
            assert_eq!(composer_draft(&format!("❯ {hint}\n────\n")), None, "{hint}");
        }
        assert_eq!(
            composer_draft("❯ Paste an image file path or URL into the prompt please\n────\n"),
            Some("Paste an image file path or URL into the prompt please".to_owned())
        );
        assert_eq!(
            composer_draft(
                "❯ Ask to monitor a running build or log and get pinged on changes please\n────\n"
            ),
            Some(
                "Ask to monitor a running build or log and get pinged on changes please".to_owned()
            )
        );
        assert_eq!(
            composer_draft("❯ please review my change\n────\n"),
            Some("please review my change".to_owned())
        );
    }

    #[test]
    fn a_codex_braille_idle_animation_is_not_a_composer_draft() {
        for screen in [
            "» ⠋⠙⠹⠸⠼\n\n  GPT default · /work/project\n",
            "» ⠁Ask Codex to do anything⠈\n\n  GPT default · /work/project\n",
            "» Ask ⠋odex to do anything\n\n  GPT default · /work/project\n",
        ] {
            assert_eq!(composer_draft(screen), None, "{screen}");
        }
        assert_eq!(
            composer_draft("» ⠋ hello ⠙\n\n  GPT default · /work/project\n"),
            Some("⠋ hello ⠙".to_owned())
        );
    }

    #[test]
    fn claude_codes_spinner_and_queued_hint_are_read() {
        let turn = read_screen(CLAUDE_QUEUED);
        assert!(turn.running);
        assert_eq!(turn.timer_seconds, Some(12 * 60 + 4));
        assert_eq!(turn.tokens, Some(8_400));
        assert_eq!(turn.queued, 1);
        assert!(
            !turn.queued_exact,
            "the hint proves one or more, not how many"
        );
        assert_eq!(turn.queue, Some(HarnessQueue::ClaudeQueued));
        let line = summary(&turn, &Backlog::default(), turn_age(&turn, None)).unwrap();
        assert!(
            line.contains("1+ inputs queued in Claude Code's queued messages"),
            "{line}"
        );
    }

    #[test]
    fn muse_times_a_step_not_the_turn_and_its_queued_input_counts() {
        let turn = read_screen(MUSE_QUEUED);
        assert!(turn.running);
        assert_eq!(turn.timer_seconds, Some(55));
        assert_eq!(turn.timer_scope, Some("step"));
        assert_eq!(
            turn_age(&turn, None),
            None,
            "a step timer is not a turn age"
        );
        assert_eq!(turn_age(&turn, Some(900.0)), Some(900.0));
        assert_eq!(turn.queued, 1);
        assert_eq!(turn.queue, Some(HarnessQueue::MuseQueued));
        let thinking = read_screen(MUSE_THINKING);
        assert!(thinking.running);
        assert_eq!(thinking.queued, 0);
    }

    #[test]
    fn quoted_rows_and_prose_are_not_a_running_turn() {
        let screen = "  • Working (3h 1m 2s • esc to interrupt)\nwe saw Working (5s • esc to interrupt) earlier\n• Ran cargo test (exit 1)\n";
        assert_eq!(read_screen(screen), ScreenTurn::default());
        // A footer segment says a turn runs even when its row is out of view; no age is known.
        let scrolled = "● Bash(make)\n  12 new messages (ctrl+End) ↓\n────\n❯\u{a0}\n────\n  ⏵⏵ auto mode on · esc to interrupt · ← 1 agent\n";
        let turn = read_screen(scrolled);
        assert!(turn.running);
        assert_eq!(turn.timer_seconds, None);
    }

    #[test]
    fn masking_the_timer_leaves_every_other_change_visible() {
        let before = "• Ran build\n\n• Working (2h 40m 18s • esc to interrupt)\n";
        let later = "• Ran build\n\n• Working (2h 41m 18s • esc to interrupt)\n";
        assert_eq!(without_timer(before), without_timer(later));
        assert!(without_timer(before).ends_with("<running turn>\n"));
        // Codex alternates its glyph and Claude Code its spinner frame and verb.
        let codex_frame = "• Ran build\n\n◦ Working (2h 41m 19s • esc to interrupt)\n";
        assert_eq!(without_timer(before), without_timer(codex_frame));
        assert_eq!(
            without_timer("✻ Sautéing… (12m 4s · ↓ 8.4k tokens · esc to interrupt)"),
            without_timer("✶ Pondering… (12m 5s · ↓ 8.4k tokens · esc to interrupt)")
        );
        // A trailing multibyte space after the row cannot split a character.
        assert!(without_timer("• Working (5s • esc to interrupt)\u{a0}\n")
            .starts_with("<running turn>"));
        let claude = "✻ Sautéing… (12m 4s · ↓ 8.4k tokens · esc to interrupt)";
        let streamed = "✻ Sautéing… (12m 9s · ↓ 8.9k tokens · esc to interrupt)";
        assert_ne!(
            without_timer(claude),
            without_timer(streamed),
            "tokens moved"
        );
        assert_eq!(
            without_timer(claude),
            without_timer("✻ Sautéing… (13m 0s · ↓ 8.4k tokens · esc to interrupt)")
        );
        assert_eq!(without_timer("plain\nscreen"), "plain\nscreen");
    }

    fn write_item(directory: &Path, id: &str, queued_at: f64) {
        fs::create_dir_all(directory).unwrap();
        fs::write(
            directory.join(format!("{id}.json")),
            json!({"id": id, "text": "x", "queued_at": queued_at}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn the_backlog_counts_waiting_prompts_and_those_typed_during_the_turn() {
        let root = scratch();
        let queue = root.as_path();
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs_f64();
        let start = now - 46.0 * 3600.0;
        write_item(&queue.join("processed"), "before", start - 600.0);
        write_item(&queue.join("processed"), "during-1", start + 3600.0);
        write_item(&queue.join("processed"), "during-2", now - 60.0);
        write_item(&queue.join("inbox"), "waiting", now - 300.0);
        let backlog = backlog(queue, now, Some(start));
        assert_eq!(backlog.waiting, 1);
        assert!((backlog.oldest_waiting_seconds.unwrap() - 300.0).abs() < 1.0);
        assert_eq!(backlog.sent_during_turn, 2);
        assert!((backlog.oldest_sent_during_turn_seconds.unwrap() - 45.0 * 3600.0).abs() < 1.0);
        let turn = read_screen(CODEX_QUEUED);
        assert_eq!(
            undelivered(&turn, &backlog),
            3,
            "two typed this turn plus one waiting"
        );
        let line = summary(&turn, &backlog, Some(46.0 * 3600.0)).unwrap();
        assert!(
            line.contains("2 messages typed during this turn, the oldest 45 h 0 m ago"),
            "{line}"
        );
        assert!(line.ends_with("1 prompt waiting in agentctl's queue, the oldest 5 min old"));
        let document = turn_document(&turn, &backlog).unwrap();
        assert_eq!(document["harness_queued"], 2);
        assert_eq!(document["undelivered"], 3);
        assert!(backlog_missing_is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    /// A scratch directory unique across threads and runs.
    pub(crate) fn scratch() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let index = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = UNIX_EPOCH.elapsed().map_or(0, |elapsed| elapsed.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "agentctl-turn-state-{}-{nanos}-{index}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn backlog_missing_is_empty() -> bool {
        backlog(Path::new("/nonexistent/agentctl-queue"), 0.0, Some(0.0)) == Backlog::default()
    }

    #[test]
    fn urgent_input_is_marked_in_its_first_line_and_queued_blocks_can_be_masked() {
        assert!(urgent("owner (urgent): stop the gate"));
        assert!(urgent("URGENT: disk full"));
        assert!(
            !urgent("an urgently worded note"),
            "the word, not a prefix of another"
        );
        assert!(!urgent("status?\nnot urgent at all"), "first line only");
        assert!(urgent("coordinator: URGENT: disk full"));
        assert!(urgent("[urgent] look now"));
        assert!(!urgent("not urgent: when you get a chance"), "negated");
        assert!(!urgent("this is urgent, I think"), "prose is not a marker");
        let masked = without_queue(CODEX_LONG);
        assert!(!masked.contains("coordinator:"), "{masked}");
        assert!(masked.contains("Working (46h 54m 14s"), "{masked}");
        assert!(masked.contains("Ask Codex to do anything"), "{masked}");
        assert!(!without_queue(MUSE_QUEUED).contains("Queued input"));
        assert!(!without_queue(CLAUDE_QUEUED).contains("Press up to edit queued messages"));
        let directory = scratch();
        let inbox = directory.join("inbox");
        fs::create_dir_all(&inbox).unwrap();
        fs::write(
            inbox.join("a.json"),
            r#"{"queued_at": 1.0, "text": "owner (urgent): look"}"#,
        )
        .unwrap();
        fs::write(
            inbox.join("b.json"),
            r#"{"queued_at": 2.0, "text": "status?"}"#,
        )
        .unwrap();
        fs::write(
            inbox.join("c.json"),
            r#"{"queued_at": 3.0, "not_after": 5000, "text": "URGENT: stale"}"#,
        )
        .unwrap();
        let cancel = directory.join("cancel");
        fs::create_dir_all(&cancel).unwrap();
        fs::write(
            inbox.join("d.json"),
            r#"{"queued_at": 4.0, "text": "(urgent) withdrawn"}"#,
        )
        .unwrap();
        fs::write(cancel.join("d.json"), r#"{"reason": "withdrawn"}"#).unwrap();
        let backlog = backlog(&directory, 10.0, None);
        assert_eq!(
            (backlog.waiting, backlog.deliverable, backlog.urgent),
            (4, 2, 1),
            "an expired or cancelled item is waiting but will never be typed"
        );
        // Quiet rows ignore a queued block that grows above the bottom and rows scrolled away.
        let grown = CODEX_LONG.replace(
            "    shift+← edit last queued message",
            "  ↳ coordinator: one more\n    shift+← edit last queued message",
        );
        assert_eq!(quiet_rows(CODEX_LONG), quiet_rows(&grown));
        let tall = format!("{}{CODEX_LONG}", "• earlier output\n".repeat(30));
        let scrolled: String = tall.lines().skip(3).collect::<Vec<_>>().join("\n");
        assert_eq!(quiet_rows(&tall), quiet_rows(&scrolled));
        assert_ne!(quiet_rows(CODEX_LONG), quiet_rows(CODEX_AFTER));
        fs::remove_dir_all(directory).ok();
    }

    #[test]
    fn ages_read_at_a_glance() {
        assert_eq!(format_age(168_854.0), "46 h 54 m");
        assert_eq!(format_age(2_400.0), "40 min");
        assert_eq!(format_age(45.4), "45 s");
        assert_eq!(format_age(-3.0), "0 s");
    }

    fn put(directory: &Path, name: &str, contents: &str) -> std::path::PathBuf {
        fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    fn set_mtime(path: &Path, seconds: f64) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs_f64(seconds))
            .unwrap();
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn promptly<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sent, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(work());
        });
        answer
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a prompt answer, not a pipe a reader blocks on")
    }

    #[test]
    fn damaged_items_are_named_never_counted_and_good_neighbours_survive() {
        // #3046: each of these alone read waiting=1, deliverable=1, so a corrupt-only
        // queue could supply the queued input for an Escape no drain would type.
        for (why, contents) in [
            ("corrupt", "{"),
            ("array", "[]"),
            ("no text", r#"{"queued_at": 1.0}"#),
            ("empty text", r#"{"text": ""}"#),
            ("blank text", r#"{"text": "  \n "}"#),
            (
                "bad attempts",
                r#"{"text": "x", "delivery_attempts": "many"}"#,
            ),
            ("non-string id", r#"{"id": 3, "text": "x"}"#),
        ] {
            let root = scratch();
            put(&root.join("inbox"), "a.json", contents);
            let scan = backlog(&root, 10.0, None);
            assert_eq!(
                (scan.waiting, scan.deliverable, scan.urgent),
                (0, 0, 0),
                "{why}: {scan:?}"
            );
            assert_eq!(scan.errors.len(), 1, "{why}: {scan:?}");
            assert!(
                summary(&ScreenTurn::default(), &scan, None)
                    .unwrap()
                    .starts_with("queue scan incomplete:"),
                "{why}"
            );
            fs::remove_dir_all(&root).unwrap();
        }
        // Shapes a regular-file reader refuses: a directory, links, a sealed file, a
        // pipe (which hung the old read), and a name no drain can see.
        let root = scratch();
        fs::create_dir_all(root.join("inbox/dir.json")).unwrap();
        std::os::unix::fs::symlink("gone", root.join("inbox/dangling.json")).unwrap();
        let outside = put(&root, "outside.json", r#"{"text": "URGENT: outside"}"#);
        std::os::unix::fs::symlink(&outside, root.join("inbox/linked.json")).unwrap();
        let sealed = put(&root.join("inbox"), "sealed.json", r#"{"text": "x"}"#);
        set_mode(&sealed, 0o000);
        let fifo = root.join("inbox/pipe.json");
        let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(fifo.as_os_str()))
            .unwrap();
        // SAFETY: the path is a NUL-terminated string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let non_utf8 = root.join("inbox").join(
            <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(vec![
                0xff, b'.', b'j', b's', b'o', b'n',
            ]),
        );
        fs::write(&non_utf8, r#"{"text": "x"}"#).unwrap();
        put(
            &root.join("inbox"),
            "good.json",
            r#"{"text": "real", "queued_at": 5.0}"#,
        );
        put(&root.join("inflight"), "bad.json", "{");
        put(
            &root.join("cancel"),
            "bad.json",
            r#"{"reason": "withdrawn"}"#,
        );
        let queue = root.clone();
        let scan = promptly(move || backlog(&queue, 10.0, None));
        assert_eq!(
            (scan.waiting, scan.deliverable, scan.urgent),
            (1, 1, 0),
            "{scan:?}"
        );
        assert_eq!(scan.errors.len(), 7, "{scan:?}");
        assert!(
            scan.errors.iter().any(|error| error.contains("non-UTF-8")),
            "{scan:?}"
        );
        set_mode(&sealed, 0o600);
        fs::remove_dir_all(&root).unwrap();

        // A corrupt processed pipe cannot hang a turn read either.
        let root = scratch();
        fs::create_dir_all(root.join("processed")).unwrap();
        let fifo = root.join("processed/pipe.json");
        let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(fifo.as_os_str()))
            .unwrap();
        // SAFETY: the path is a NUL-terminated string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let queue = root.clone();
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs_f64();
        let scan = promptly(move || backlog(&queue, now, Some(now - 60.0)));
        assert_eq!(scan.sent_during_turn, 0);
        assert_eq!(scan.errors.len(), 1, "{scan:?}");
        fs::remove_dir_all(&root).unwrap();

        // The turn document names damage beside a running turn with no proved count,
        // and an idle screen still makes no turn of it.
        let root = scratch();
        put(&root.join("inbox"), "a.json", "{");
        let scan = backlog(&root, 10.0, None);
        let running =
            read_screen("• Working (5m 0s • esc to interrupt)\n\n» Ask Codex to do anything\n");
        let document = turn_document(&running, &scan).unwrap();
        assert_eq!(document["agentctl_waiting"], 0);
        assert_eq!(document["undelivered"], 0);
        assert_eq!(document["queue_errors"].as_array().unwrap().len(), 1);
        assert!(
            document["summary"]
                .as_str()
                .unwrap()
                .contains("queue scan incomplete:"),
            "{document}"
        );
        assert!(turn_document(&ScreenTurn::default(), &scan).is_none());
        // An item that moved away between listing and reading is no damage.
        let mut quiet = Backlog::default();
        assert!(read_item(&root.join("inbox/gone.json"), "gone", &mut quiet).is_none());
        assert!(quiet.errors.is_empty(), "{quiet:?}");
        fs::remove_dir_all(&root).unwrap();

        // Errors are bounded, with the rest counted, and one line each.
        let root = scratch();
        for index in 0..20 {
            put(&root.join("inbox"), &format!("b{index:02}.json"), "{");
        }
        put(&root.join("inbox"), "a\nnewline.json", "{");
        let scan = backlog(&root, 10.0, None);
        assert_eq!(
            (scan.errors.len(), scan.errors_omitted),
            (16, 5),
            "{scan:?}"
        );
        assert!(
            scan.errors.iter().all(|error| !error.contains('\n')),
            "{scan:?}"
        );
        assert!(scan.errors[0].contains("\\u{a}"), "{scan:?}");
        let document = turn_document(&running, &scan).unwrap();
        assert_eq!(document["queue_errors_omitted"], 5);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn whole_lanes_and_set_aside_evidence_do_not_vanish() {
        assert_eq!(
            backlog(Path::new("/nonexistent/agentctl-queue"), 0.0, Some(0.0)),
            Backlog::default()
        );
        // A sealed inbox beside a proved inbox.v2 item.
        let root = scratch();
        put(&root.join("inbox"), "a.json", r#"{"text": "hidden"}"#);
        put(
            &root.join("inbox.v2"),
            "b.json",
            r#"{"text": "real", "queued_at": 5.0}"#,
        );
        set_mode(&root.join("inbox"), 0o000);
        let scan = backlog(&root, 10.0, None);
        assert_eq!((scan.waiting, scan.deliverable), (1, 1), "{scan:?}");
        assert_eq!(scan.errors.len(), 1, "{scan:?}");
        set_mode(&root.join("inbox"), 0o700);
        fs::remove_dir_all(&root).unwrap();

        for why in [
            "file lane",
            "dangling lane",
            "linked lane",
            "sealed processed",
        ] {
            let root = scratch();
            match why {
                "file lane" => {
                    fs::write(root.join("inbox"), "x").unwrap();
                }
                "dangling lane" => {
                    std::os::unix::fs::symlink("gone", root.join("inbox")).unwrap();
                }
                "linked lane" => {
                    put(&root.join("outside"), "a.json", r#"{"text": "outside"}"#);
                    std::os::unix::fs::symlink(root.join("outside"), root.join("inbox")).unwrap();
                }
                _ => {
                    put(
                        &root.join("processed"),
                        "a.json",
                        r#"{"text": "x", "queued_at": 9.0}"#,
                    );
                    set_mode(&root.join("processed"), 0o000);
                }
            }
            let scan = backlog(&root, 10.0, Some(0.0));
            assert_eq!(
                (scan.waiting, scan.deliverable, scan.sent_during_turn),
                (0, 0, 0),
                "{why}: {scan:?}"
            );
            assert_eq!(scan.errors.len(), 1, "{why}: {scan:?}");
            if why == "sealed processed" {
                set_mode(&root.join("processed"), 0o700);
            }
            fs::remove_dir_all(&root).unwrap();
        }

        // The queue root itself: a file, a link and a sealed directory are errors,
        // where a missing one above was empty.
        let root = scratch();
        let file = put(&root, "queue", "x");
        assert_eq!(backlog(&file, 10.0, None).errors.len(), 1);
        std::os::unix::fs::symlink("gone", root.join("dangling")).unwrap();
        assert_eq!(backlog(&root.join("dangling"), 10.0, None).errors.len(), 1);
        put(&root.join("sealed/inbox"), "a.json", r#"{"text": "x"}"#);
        set_mode(&root.join("sealed"), 0o000);
        let scan = backlog(&root.join("sealed"), 10.0, Some(0.0));
        assert_eq!(scan.waiting, 0);
        assert!(!scan.errors.is_empty(), "{scan:?}");
        set_mode(&root.join("sealed"), 0o700);
        fs::remove_dir_all(&root).unwrap();

        // Unreadable tombstone evidence proves no deliverable item: the old scan
        // typed past a sealed cancel/ holding the item's tombstone.
        let root = scratch();
        put(
            &root.join("inbox"),
            "a.json",
            r#"{"text": "URGENT: withdrawn", "queued_at": 5.0}"#,
        );
        put(&root.join("cancel"), "a.json", r#"{"reason": "withdrawn"}"#);
        set_mode(&root.join("cancel"), 0o000);
        let scan = backlog(&root, 10.0, None);
        assert_eq!(
            (scan.waiting, scan.deliverable, scan.urgent),
            (1, 0, 0),
            "{scan:?}"
        );
        assert!(
            scan.errors
                .iter()
                .any(|error| error.contains("cancel evidence")),
            "{scan:?}"
        );
        set_mode(&root.join("cancel"), 0o700);
        // Readable, the tombstone retires it with no error; a cancelled/ file does not.
        let scan = backlog(&root, 10.0, None);
        assert_eq!((scan.waiting, scan.deliverable), (1, 0));
        assert!(scan.errors.is_empty(), "{scan:?}");
        fs::remove_dir_all(root.join("cancel")).unwrap();
        fs::write(root.join("cancelled"), "x").unwrap();
        let scan = backlog(&root, 10.0, None);
        assert_eq!((scan.waiting, scan.deliverable), (1, 0), "{scan:?}");
        assert_eq!(scan.errors.len(), 1, "{scan:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn caps_are_deterministic_duplicates_settled_and_legacy_times_placed() {
        let root = scratch();
        for index in 0..2005 {
            put(
                &root.join("inbox"),
                &format!("i{index:04}.json"),
                if index == 2004 {
                    "{"
                } else {
                    r#"{"text": "x", "queued_at": 900.0}"#
                },
            );
        }
        // Old processed names come first by name and cannot crowd out this turn's;
        // the relevant ones are then capped by name too.
        for index in 0..2000 {
            let path = put(
                &root.join("processed"),
                &format!("a{index:04}.json"),
                r#"{"text": "old", "queued_at": 100.0}"#,
            );
            set_mtime(&path, 100.0);
        }
        for index in 0..2005 {
            let path = put(
                &root.join("processed"),
                &format!("z{index:04}.json"),
                r#"{"text": "x", "queued_at": 1500.0}"#,
            );
            set_mtime(&path, 1500.0);
        }
        let scan = backlog(&root, 2000.0, Some(1000.0));
        assert_eq!(
            (scan.waiting, scan.deliverable, scan.sent_during_turn),
            (2000, 2000, 2000),
            "{scan:?}"
        );
        assert_eq!(
            scan.errors.len(),
            2,
            "two truncations, no unread damage: {scan:?}"
        );
        assert!(
            scan.errors[0].contains("holds 2005 items; only the first 2000 by name"),
            "{scan:?}"
        );
        assert!(
            scan.errors[1].contains("2005 items this turn may have typed"),
            "{scan:?}"
        );
        fs::remove_dir_all(&root).unwrap();

        // A rename seen twice is looked at again; a duplicate that stands is named
        // with none of its copies counted, beside the item that can be proved.
        let mut looks = 0;
        let lane = |name: &'static str, ids: &[&str]| {
            (
                name,
                ids.iter()
                    .map(|id| std::path::PathBuf::from(format!("/q/{name}/{id}.json")))
                    .collect(),
            )
        };
        let settled = settled_enumeration(|| {
            looks += 1;
            Enumeration {
                lanes: if looks == 1 {
                    vec![lane("inbox", &["a"]), lane("inflight", &["a"])]
                } else {
                    vec![lane("inbox", &[]), lane("inflight", &["a"])]
                },
                errors: Vec::new(),
            }
        });
        assert_eq!(looks, 2);
        assert!(duplicate_ids(&settled.lanes).is_empty());
        let mut looks = 0;
        settled_enumeration(|| {
            looks += 1;
            Enumeration {
                lanes: vec![lane("inbox", &["a"]), lane("inflight", &["a"])],
                errors: Vec::new(),
            }
        });
        assert_eq!(looks, 6, "a bound, not a wait");

        let root = scratch();
        for lane_name in ["inbox", "inbox.v2", "inflight", "processed"] {
            let path = put(
                &root.join(lane_name),
                "a.json",
                r#"{"text": "x", "queued_at": 1500.0}"#,
            );
            set_mtime(&path, 1500.0);
        }
        put(
            &root.join("inbox"),
            "b.json",
            r#"{"text": "real", "queued_at": 1900.0}"#,
        );
        let scan = backlog(&root, 2000.0, Some(1000.0));
        assert_eq!(
            (scan.waiting, scan.deliverable, scan.sent_during_turn),
            (1, 1, 0),
            "{scan:?}"
        );
        assert_eq!(scan.errors.len(), 1, "{scan:?}");
        assert!(
            scan.errors[0].contains("multiple queue phases (inbox, inbox.v2, inflight, processed)"),
            "{scan:?}"
        );
        let scan = backlog(&root, 2000.0, None);
        assert_eq!(
            (scan.waiting, scan.deliverable, scan.errors.len()),
            (1, 1, 1),
            "no turn start hides no processed copy: {scan:?}"
        );
        fs::remove_dir_all(&root).unwrap();

        // Legacy and damaged times: absent and text placed by file time, a negative
        // one named and placed the same way, a future one age zero, corrupt named.
        let root = scratch();
        for (name, contents, mtime) in [
            ("good.json", r#"{"text": "x", "queued_at": 1200.0}"#, 1200.0),
            ("absent.json", r#"{"text": "x"}"#, 1500.0),
            (
                "text.json",
                r#"{"text": "x", "queued_at": "10:00"}"#,
                1600.0,
            ),
            (
                "negative.json",
                r#"{"text": "x", "queued_at": -1e308}"#,
                1700.0,
            ),
            ("corrupt.json", "{", 1800.0),
        ] {
            set_mtime(&put(&root.join("processed"), name, contents), mtime);
        }
        set_mtime(
            &put(
                &root.join("inbox"),
                "neg.json",
                r#"{"text": "x", "queued_at": -5.0}"#,
            ),
            1900.0,
        );
        put(
            &root.join("inbox"),
            "future.json",
            r#"{"text": "x", "queued_at": 999999.0}"#,
        );
        put(
            &root.join("inbox"),
            "stale.json",
            r#"{"text": "URGENT: stale", "queued_at": 1900.0, "not_after": "soon"}"#,
        );
        let scan = backlog(&root, 2000.0, Some(1000.0));
        assert_eq!(scan.sent_during_turn, 4, "{scan:?}");
        assert_eq!(
            (scan.waiting, scan.deliverable, scan.urgent),
            (3, 2, 0),
            "{scan:?}"
        );
        assert_eq!(scan.oldest_waiting_seconds, Some(100.0), "{scan:?}");
        assert_eq!(scan.errors.len(), 3, "corrupt and two queued_at: {scan:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn tall_and_wrapped_queues_are_read_and_an_old_block_is_not() {
        let codex = |items: usize, rows: usize| {
            let mut screen = "• output\n\n• Working (2h 0m 0s • esc to interrupt)\n\n• Queued follow-up inputs\n".to_owned();
            for index in 0..items {
                screen.push_str(&format!("  ↳ prompt {index}\n"));
                for _ in 1..rows {
                    screen.push_str("    wrapped\n");
                }
            }
            screen.push_str(
                "    shift+← edit last queued message\n\n» Ask Codex to do anything\n\n  footer\n",
            );
            screen
        };
        for (items, rows) in [(18, 3), (20, 3), (70, 1)] {
            let turn = read_screen(&codex(items, rows));
            assert!(turn.running, "{items}x{rows}: {turn:?}");
            assert_eq!(turn.timer_seconds, Some(7200));
            assert_eq!(
                (turn.queued, turn.queued_exact, turn.queued_preview.len()),
                (items, true, items),
                "{items}x{rows}"
            );
        }
        // Codex's two queues standing together, the upper one past the window.
        let mut both =
            "• Working (2h 0m 0s • esc to interrupt)\n\n• Queued follow-up inputs\n".to_owned();
        for index in 0..30 {
            both.push_str(&format!("  ↳ end {index}\n"));
        }
        both.push_str("\n• Messages to be submitted after next tool call\n");
        for index in 0..70 {
            both.push_str(&format!("  ↳ tool {index}\n"));
        }
        both.push_str("\n» Ask Codex to do anything\n");
        let turn = read_screen(&both);
        assert_eq!(
            (turn.running, turn.queued, turn.queue),
            (true, 100, Some(HarnessQueue::CodexEndOfTurn)),
            "{turn:?}"
        );

        let muse = |items: usize| {
            let mut screen =
                "◇ Thinking (55s · esc to interrupt)\n◆ Queued input · ↑ to edit\n".to_owned();
            for index in 0..items {
                let glyph = if index + 1 == items { '└' } else { '├' };
                screen.push_str(&format!("{glyph} prompt {index}\n"));
            }
            screen.push_str("────\n❯\n────\n  footer\n");
            screen
        };
        let turn = read_screen(&muse(70));
        assert_eq!(
            (
                turn.running,
                turn.timer_seconds,
                turn.queued,
                turn.queued_exact
            ),
            (true, Some(55), 70, true),
            "{turn:?}"
        );

        // Wrapped Muse items, either glyph, and a heading standing alone.
        for screen in [
            "◇ Thinking (55s · esc to interrupt)\n◆ Queued input · ↑ to edit\n├ first\n  wrapped\n└ second\n────\n❯\n",
            "◇ Thinking (55s · esc to interrupt)\n◆ Queued input · ↑ to edit\n└ first\n  wrapped\n\n└ second\n────\n❯\n",
        ] {
            let turn = read_screen(screen);
            assert_eq!((turn.queued, turn.queued_exact, turn.queued_preview.len()), (2, true, 2), "{screen}");
            assert_eq!(queued_ui_entries(screen), ["first", "second"]);
            assert!(!without_queue(screen).contains("wrapped"), "{screen}");
            assert!(!without_queue(screen).contains("second"), "{screen}");
        }
        let heading = "◇ Thinking (55s · esc to interrupt)\n◆ Queued input · ↑ to edit\n────\n❯\n";
        let turn = read_screen(heading);
        assert_eq!(
            (turn.queued, turn.queued_exact, turn.queued_preview.len()),
            (1, false, 0)
        );
        assert!(queued_ui_entries(heading)[0].contains("does not show"));

        // Queue growth changes no quiet row, wrapped or tall.
        let small = "• output\n• Working (2h 0m 0s • esc to interrupt)\n◆ Queued input\n└ one\n────\n❯\n  footer\n";
        let mut grown =
            "• output\n• Working (2h 0m 0s • esc to interrupt)\n◆ Queued input\n".to_owned();
        for index in 0..40 {
            grown.push_str(&format!("├ prompt {index}\n  wrapped {index}\n"));
        }
        grown.push_str("└ last\n────\n❯\n  footer\n");
        assert_eq!(quiet_rows(small), quiet_rows(&grown));
        assert_eq!(quiet_rows(&codex(1, 1)), quiet_rows(&codex(70, 2)));

        // An old block with ordinary output under it stays old, timer and all.
        let mut old = codex(4, 1);
        for index in 0..80 {
            old.push_str(&format!("• later output {index}\n"));
        }
        old.push_str("\n» Ask Codex to do anything\n");
        let turn = read_screen(&old);
        assert_eq!((turn.running, turn.queued), (false, 0), "{turn:?}");
    }

    #[test]
    fn negated_urgent_markers_and_uncountable_tokens_do_not_lie() {
        for text in [
            "not urgent: whenever",
            "non-urgent: whenever",
            "not-urgent: whenever",
            "no-urgent: whenever",
            "isn't urgent: whenever",
            "isn’t urgent: whenever",
            "never urgent: whenever",
            "not really urgent: whenever",
            "no longer urgent: whenever",
            "not at all urgent: whenever",
            "(urgent] look",
            "[urgent) look",
        ] {
            assert!(!urgent(text), "{text}");
        }
        for text in [
            "URGENT: disk full",
            "coordinator: URGENT: disk full",
            "not stale, urgent: disk full",
            "no delay - urgent: disk full",
            "owner (urgent): stop",
            "[urgent] look",
        ] {
            assert!(urgent(text), "{text}");
        }
        let root = scratch();
        put(
            &root.join("inbox"),
            "a.json",
            r#"{"text": "non-urgent: whenever", "queued_at": 5.0}"#,
        );
        assert_eq!(backlog(&root, 10.0, None).urgent, 0);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(parse_tokens("↓ 8.4k tokens"), Some(8400));
        assert_eq!(parse_tokens("812 tokens"), Some(812));
        assert_eq!(parse_tokens("↑ 1.2m tokens"), Some(1_200_000));
        for segment in [
            "inf tokens",
            "NaN tokens",
            "1e3k tokens",
            "+8k tokens",
            "-8k tokens",
            "8. tokens",
            "1.2.3k tokens",
            "99999999999999999999999m tokens",
        ] {
            assert_eq!(parse_tokens(segment), None, "{segment}");
        }
        // No esc segment either, so an uncountable counter is no running row.
        assert!(!read_screen("✻ Baking… (12m 4s · ↓ inf tokens)\n").running);
        assert_eq!(format_age(f64::INFINITY), "unknown");
        assert_eq!(format_age(f64::NAN), "unknown");
        assert_eq!(format_age(1e308), "unknown");
    }
}
