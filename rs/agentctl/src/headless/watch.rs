//! What `agentctl watch-agents` knows about a headless agent (`#589 headless-watch`).
//!
//! A headless agent has no screen to read: its status comes from the wrapper (through the
//! record's status row) and from the tail of its event log. This module reduces the newest
//! events to a [`View`]: whether a turn is open and since when, when the log last moved, the
//! tool running now, and the last prose of the last finished turn, where a verdict
//! (`DONE:` / `BLOCKED:`) is read. The watcher's episode logic does the rest.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use super::events::{self, Event};

/// Bytes read from the end of the log each pass: enough for the last turns of a busy agent
/// without reading a whole segment.
pub const RECENT_BYTES: u64 = 512 * 1024;

/// A headless agent as the event log shows it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct View {
    /// `seq` of the newest event, 0 when the log is empty.
    pub last_seq: u64,
    /// When the newest event was written, in Unix seconds.
    pub last_event_at: Option<f64>,
    /// The newest turn number.
    pub turn: u64,
    /// When the open turn began, in Unix seconds; `None` when no turn is open.
    pub busy_since: Option<f64>,
    /// When the last turn ended, in Unix seconds.
    pub turn_completed_at: Option<f64>,
    /// How the last turn ended (`completed`, `interrupted`, `error`).
    pub last_outcome: Option<String>,
    /// Why the last turn failed, typed (#3091): the wrapper's
    /// `turn.completed` `error` (`class`, wire `kind`, `message`,
    /// `retryable`, and quota or HTTP detail when the harness gave
    /// it). A newer turn clears it.
    pub last_error: Option<Value>,
    /// The prose of the last finished turn, last message last.
    pub last_text: Vec<String>,
    /// The tool call running now: tool, summary, and when it started (Unix seconds).
    /// The oldest of [`View::open_tools`], kept for the stall notice's one line.
    pub open_tool: Option<(String, String, f64)>,
    /// Every tool call the open turn started and has not completed (#3473
    /// agentctl-stuck-turn-selfheal): tool use ID, tool, summary, and when it
    /// started. Parallel calls used to collapse into one, so a sibling's
    /// completion could clear a call that was still open.
    pub open_tools: Vec<(String, String, String, f64)>,
    /// Decisions this turn made whose tool call never completed (#3473):
    /// approval ID, tool use ID, tool, summary, when, and the decision
    /// itself. A decided call owes a result at once, so one of these
    /// beside a quiet log is a broken invariant rather than long work, and
    /// the decision travels with it because an approval the host refused
    /// must never be reported as a denial.
    pub unresolved_decisions: Vec<(String, String, String, String, f64, String)>,
    /// When the log last recorded progress — a turn, message, tool, compact
    /// or approval event — and that event's sequence. Queueing, status and
    /// error events don't count, so the watcher's own unanswered interrupt
    /// can't make a hung turn look freshly active.
    pub last_progress_at: Option<f64>,
    /// The sequence of [`View::last_progress_at`].
    pub last_progress_seq: u64,
    /// The wrapper is restarting a harness that exited (`status: unreachable`).
    pub restarting: bool,
    /// The newest lifecycle event (`lifecycle.takeover`, `lifecycle.stopped`, ...).
    pub lifecycle: Option<String>,
    /// The oldest permission prompt waiting for the owner (`#671 headless-approval-surface`):
    /// its ID, tool, summary, and when it was asked (Unix seconds).
    pub pending_approval: Option<(String, String, String, f64)>,
    /// Why the log could not be read, when it could not (#3091): an
    /// unreadable log is no proof of anything, so this view must
    /// never count as a clean empty one.
    pub unreadable: Option<String>,
}

/// Whether an event is work rather than traffic (#3473). The wrapper and
/// the watcher share this one table, so a recovery step's expected
/// progress means the same thing on both sides.
#[must_use]
pub fn is_progress(kind: &str) -> bool {
    matches!(
        kind,
        "turn.started"
            | "turn.completed"
            | "assistant.text"
            | "tool.started"
            | "tool.completed"
            | "compact.started"
            | "compact.completed"
            | "approval.requested"
            | "approval.decided"
    )
}

fn seconds(ts: u64) -> f64 {
    ts as f64 / 1000.0
}

/// The view the events (oldest first) give.
#[must_use]
pub fn view(events: &[Event]) -> View {
    let mut view = View::default();
    let mut text: Vec<String> = Vec::new();
    let mut pending: Vec<(String, String, String, f64)> = Vec::new();
    let field = |event: &Event, key: &str| event.data[key].as_str().unwrap_or("").to_owned();
    for event in events {
        view.last_seq = event.seq;
        view.last_event_at = Some(seconds(event.ts));
        view.turn = view.turn.max(event.turn);
        // Progress is work, not traffic (#3473): input queueing behind a
        // hung turn, a status row and an error about an unanswered
        // interrupt all leave this clock where it stood.
        if is_progress(&event.kind) {
            view.last_progress_at = Some(seconds(event.ts));
            view.last_progress_seq = event.seq;
        }
        match event.kind.as_str() {
            "turn.started" => {
                view.last_error = None;
                view.busy_since = Some(seconds(event.ts));
                view.open_tool = None;
                view.open_tools.clear();
                view.unresolved_decisions.clear();
                pending.clear();
                text.clear();
            }
            // #2421: a prompt denied at once by policy waits for nobody.
            "approval.requested" if event.data["policy"] == "deny-at-once" => {}
            "approval.requested" => {
                pending.push((
                    field(event, "id"),
                    field(event, "tool"),
                    field(event, "summary"),
                    seconds(event.ts),
                ));
            }
            "approval.decided" => {
                let id = event.data["id"].as_str().unwrap_or("");
                pending.retain(|(pending, ..)| pending != id);
                // A denial owes its call a result (#3473). A decision with
                // no tool use ID names nothing a completion could answer,
                // so it proves nothing either way and isn't tracked.
                let tool_use_id = field(event, "tool_use_id");
                if event.data["decision"] == "denied"
                    && !tool_use_id.is_empty()
                    && !view
                        .unresolved_decisions
                        .iter()
                        .any(|(_, open, ..)| *open == tool_use_id)
                {
                    view.unresolved_decisions.push((
                        id.to_owned(),
                        tool_use_id,
                        field(event, "tool"),
                        field(event, "summary"),
                        seconds(event.ts),
                        "denied".to_owned(),
                    ));
                }
            }
            "turn.completed" => {
                view.busy_since = None;
                view.open_tool = None;
                view.open_tools.clear();
                view.unresolved_decisions.clear();
                pending.clear();
                view.turn_completed_at = Some(seconds(event.ts));
                view.last_outcome = event.data["outcome"].as_str().map(str::to_owned);
                view.last_error = event
                    .data
                    .get("error")
                    .filter(|error| error.is_object())
                    .cloned();
                view.last_text = std::mem::take(&mut text);
            }
            "assistant.text" => {
                if let Some(prose) = event.data["text"].as_str() {
                    text.push(prose.to_owned());
                }
            }
            "tool.started" => {
                let id = field(event, "tool_use_id");
                if !view.open_tools.iter().any(|(open, ..)| *open == id) {
                    view.open_tools.push((
                        id,
                        field(event, "tool"),
                        field(event, "summary"),
                        seconds(event.ts),
                    ));
                }
            }
            "tool.completed" => {
                // Only the call it names closes (#3473); an unnamed
                // completion can only close an unnamed call.
                let id = field(event, "tool_use_id");
                if let Some(index) = view.open_tools.iter().position(|(open, ..)| *open == id) {
                    view.open_tools.remove(index);
                }
                view.unresolved_decisions
                    .retain(|(_, open, ..)| *open != id);
            }
            // A decision the host refused, or one the wrapper couldn't
            // build at all, leaves its call owing a result just as a lost
            // denial does (#3473).
            "error"
                if matches!(
                    event.data["class"].as_str(),
                    Some("approval_decide_refused" | "approval_answer_unbuildable")
                ) =>
            {
                let tool_use_id = field(event, "tool_use_id");
                if !tool_use_id.is_empty()
                    && !view
                        .unresolved_decisions
                        .iter()
                        .any(|(_, open, ..)| *open == tool_use_id)
                {
                    view.unresolved_decisions.push((
                        field(event, "id"),
                        tool_use_id,
                        field(event, "tool"),
                        field(event, "summary"),
                        seconds(event.ts),
                        field(event, "decision"),
                    ));
                }
            }
            "status" => {
                view.restarting = event.data["status"] == "unreachable";
            }
            kind if kind.starts_with("lifecycle.") => {
                view.lifecycle = Some(kind.to_owned());
                // A harness that exited ends any open turn; the wrapper restarts it or stops.
                if matches!(
                    kind,
                    "lifecycle.harness_exited" | "lifecycle.stopped" | "lifecycle.started"
                ) {
                    view.busy_since = None;
                    view.open_tool = None;
                    view.open_tools.clear();
                    view.unresolved_decisions.clear();
                    pending.clear();
                }
            }
            _ => {}
        }
    }
    view.pending_approval = pending.into_iter().next();
    view.open_tool = view
        .open_tools
        .first()
        .map(|(_, tool, summary, at)| (tool.clone(), summary.clone(), *at));
    view
}

/// The view of the log in `dir`, from its newest [`RECENT_BYTES`].
pub fn read(dir: &Path) -> std::io::Result<View> {
    Ok(view(&events::read_recent(dir, RECENT_BYTES)?))
}

/// [`read`], with a failure kept in the view (#3091 review): the
/// watcher used to default an unreadable log to an empty view and
/// then count that view as proof in the health sweep.
#[must_use]
pub fn read_or_unreadable(dir: &Path) -> View {
    read(dir).unwrap_or_else(|error| View {
        unreadable: Some(error.to_string()),
        ..View::default()
    })
}

/// The verdict of the last finished turn: the first line of its last message that has one,
/// searching from the last message back, that starts with one of `markers`.
#[must_use]
pub fn verdict(view: &View, markers: &[String]) -> Option<String> {
    view.last_text.iter().rev().find_map(|message| {
        message.lines().find_map(|line| {
            let line = line.trim_start().trim_start_matches(['*', '_', '#', ' ']);
            markers
                .iter()
                .any(|marker| line.starts_with(marker.as_str()))
                .then(|| line.trim_end().chars().take(200).collect())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::events::EventWriter;
    use serde_json::json;

    #[test]
    fn the_view_follows_turns_tools_and_lifecycle() {
        let dir = std::env::temp_dir().join(format!(
            "agentctl-hwatch-{}-{}",
            std::process::id(),
            events::now_millis()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("events");
        let mut writer = EventWriter::open(&log, "a").unwrap();
        writer.begin_turn();
        writer
            .append("turn.started", None, json!({"cause": "input"}))
            .unwrap();
        writer
            .append(
                "assistant.text",
                None,
                json!({"text": "BLOCKED: need a decision"}),
            )
            .unwrap();
        writer
            .append("turn.completed", None, json!({"outcome": "completed"}))
            .unwrap();
        writer.begin_turn();
        writer
            .append("turn.started", None, json!({"cause": "input"}))
            .unwrap();
        writer
            .append(
                "tool.started",
                None,
                json!({"tool": "Bash", "summary": "sleep 9"}),
            )
            .unwrap();
        let busy = read(&log).unwrap();
        assert_eq!(busy.turn, 2);
        assert!(busy.busy_since.is_some());
        assert_eq!(
            busy.open_tool.as_ref().map(|tool| tool.1.as_str()),
            Some("sleep 9")
        );
        let markers = vec!["DONE:".to_owned(), "BLOCKED:".to_owned()];
        assert_eq!(
            verdict(&busy, &markers).as_deref(),
            Some("BLOCKED: need a decision")
        );
        writer
            .append("tool.completed", None, json!({"ok": true}))
            .unwrap();
        writer
            .append("assistant.text", None, json!({"text": "Still going."}))
            .unwrap();
        writer
            .append("turn.completed", None, json!({"outcome": "interrupted"}))
            .unwrap();
        let idle = read(&log).unwrap();
        assert_eq!(idle.busy_since, None);
        assert_eq!(idle.open_tool, None);
        assert_eq!(idle.last_outcome.as_deref(), Some("interrupted"));
        assert_eq!(
            verdict(&idle, &markers),
            None,
            "an older turn's verdict does not count"
        );
        assert_eq!(idle.last_seq, 8);
        // A harness that exits inside a turn closes it.
        writer.begin_turn();
        writer.append("turn.started", None, json!({})).unwrap();
        writer
            .append("lifecycle.harness_exited", None, json!({"code": 1}))
            .unwrap();
        assert_eq!(read(&log).unwrap().busy_since, None);
        // A permission prompt waits until it is decided, and only that decision clears it; the
        // next one waiting then shows.
        writer.begin_turn();
        writer.append("turn.started", None, json!({})).unwrap();
        writer
            .append(
                "approval.requested",
                None,
                json!({"id": "a13", "tool": "Bash", "summary": "rm x"}),
            )
            .unwrap();
        let asked = read(&log).unwrap();
        let pending = asked
            .pending_approval
            .as_ref()
            .map(|(id, tool, summary, _)| (id.as_str(), tool.as_str(), summary.as_str()));
        assert_eq!(pending, Some(("a13", "Bash", "rm x")));
        let append = |writer: &mut EventWriter, kind: &str, data: serde_json::Value| {
            writer.append(kind, None, data).unwrap();
        };
        append(
            &mut writer,
            "approval.requested",
            json!({"id": "a14", "tool": "Bash", "summary": "rm y"}),
        );
        append(
            &mut writer,
            "approval.decided",
            json!({"id": "a9", "decision": "denied"}),
        );
        let oldest = |view: View| view.pending_approval.map(|(id, ..)| id);
        assert_eq!(oldest(read(&log).unwrap()).as_deref(), Some("a13"));
        append(
            &mut writer,
            "approval.decided",
            json!({"id": "a13", "decision": "approved"}),
        );
        assert_eq!(oldest(read(&log).unwrap()).as_deref(), Some("a14"));
        append(
            &mut writer,
            "approval.decided",
            json!({"id": "a14", "decision": "approved"}),
        );
        assert_eq!(oldest(read(&log).unwrap()), None);
        // The recent window skips a line it cuts and still sees the newest events.
        let recent = events::read_recent(&log, 300).unwrap();
        assert!(
            !recent.is_empty() && recent.last().unwrap().seq == 16,
            "{recent:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
