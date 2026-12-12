//! Muse: launch arguments, screen phrases, and its session journal.
//!
//! Muse's ruled editor is read by [`crate::client::muse_editor`] and its forms by
//! [`crate::harness_tui::muse`]; this module names them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{FollowupPolicy, HarnessAdapter, ScreenMarkers};

/// Muse.
pub struct Muse;

static MARKERS: ScreenMarkers = ScreenMarkers {
    // Muse draws its queued inputs as a block (`◆ Queued input`), read by `turn_state`.
    queue_hints: &[],
    // Its approval and workspace-trust prompts. The bare words
    // "workspace trust" are not a marker: transcript prose mentioning
    // them is not a prompt (#2969 muse-trust-prompt-false-positive).
    approval: &[
        "approval required",
        "requires approval",
        "approve this",
        "trust this workspace",
        "do you trust",
    ],
    reply_bullets: &['◆'],
    user_turn_glyphs: &['❯'],
    tool_output_glyphs: &['└'],
    // `◆`/`◇`/`◈` open its running row (`◇ Calling tools (30s · esc to interrupt)`), which
    // animates through all three.
    running_glyphs: &['◆', '◇', '◈'],
    // Attribution not recorded where the placeholder was added; kept with the editor it most
    // resembles.
    composer_placeholders: &["Type your message"],
};

impl HarnessAdapter for Muse {
    /// The runtime (`muse.real`, or the `muse` launcher that execs it) stays
    /// the pane's foreground group leader while its helpers share the
    /// terminal, as Codex's runtime does: without this the pane pin fails
    /// whenever Muse spawns a helper, and no session can be captured
    /// (#1934 agentctl-restore-muse-sessions-and-timeout).
    fn native_group_leader(&self, executable: &Path) -> bool {
        executable
            .file_name()
            .is_some_and(|name| name == "muse" || name == "muse.real")
    }

    fn name(&self) -> &'static str {
        "muse"
    }

    fn display_name(&self) -> &'static str {
        "Muse"
    }

    fn markers(&self) -> &'static ScreenMarkers {
        &MARKERS
    }

    fn structured_launch(&self) -> bool {
        true
    }

    fn launch_arguments(
        &self,
        model: Option<&str>,
        resume: Option<&str>,
    ) -> (Vec<String>, Vec<String>) {
        let mut before = Vec::new();
        if let Some(model) = model.filter(|value| !value.is_empty()) {
            before.extend(["--model".to_owned(), model.to_owned()]);
        }
        // `resume ID` is a subcommand that must come after every option.
        let mut after = Vec::new();
        if let Some(resume) = resume.filter(|value| !value.is_empty()) {
            after.extend(["resume".to_owned(), resume.to_owned()]);
        }
        (before, after)
    }

    fn reasoning_arguments(&self, effort: &str) -> Option<Vec<String>> {
        Some(vec!["--reasoning-effort".to_owned(), effort.to_owned()])
    }

    /// Inside a userns slot box the `muse` launcher dies setting its effective
    /// UID to root (the box maps no inner root), so a boxed launch runs the
    /// runtime beside it (`muse.real`) directly. The box is the sandbox.
    fn boxed_executable(&self, executable: &Path) -> Option<PathBuf> {
        boxed_runtime(executable)
    }

    /// The runtime runs without its shell sandbox inside a box (see
    /// [`Self::boxed_executable`]); the launcher passes the same flag itself
    /// when it forks the runtime unboxed.
    fn boxed_arguments(&self, arguments: Vec<String>) -> Vec<String> {
        boxed_arguments(arguments)
    }

    /// Muse has no resume of a conversation agentctl names (#741): a fresh start is the
    /// recorded arguments with no selector; Muse mints its own session, recorded at anchor.
    fn fresh_arguments(&self, rest: Vec<String>, _conversation: &str) -> Option<Vec<String>> {
        Some(rest)
    }

    fn split_conversation(&self, argv: &[String]) -> Option<super::Conversations> {
        let mut values = Vec::new();
        let mut rest = argv;
        if rest.len() >= 2 && rest[rest.len() - 2] == "resume" {
            values.push(rest[rest.len() - 1].clone());
            rest = &rest[..rest.len() - 2];
        }
        if rest.iter().any(|item| item == "resume") {
            return Some(Err(
                "recorded Muse arguments name resume in an unsupported position".to_owned(),
            ));
        }
        Some(Ok((values, rest.to_vec())))
    }

    fn followup_policy(&self) -> FollowupPolicy {
        FollowupPolicy::WhenVerified
    }

    fn followup_tui(&self) -> Option<&'static dyn crate::harness_tui::HarnessTui> {
        crate::harness_tui::followup_tui(Some("muse"))
    }

    fn transcript_path(&self, hints: &super::transcript::Hints<'_>) -> Option<PathBuf> {
        transcript_path(hints)
    }

    fn read_transcript(&self, lines: &[&[u8]], activity: &mut super::transcript::Activity) {
        read_transcript(lines, activity);
    }

    fn transcript_model(&self, lines: &[&[u8]]) -> Option<String> {
        transcript_model(lines)
    }

    fn transcript_took(
        &self,
        hints: &super::transcript::Hints<'_>,
        prompt: &str,
        since: f64,
    ) -> Option<&'static str> {
        journal_took_prompt(&transcript_path(hints)?, prompt, since)
    }

    /// The sessions the runtime holds open, sub-agents' excepted: each one's directory name.
    /// The runtime holds its session directory itself open (and at times only
    /// its journal), not always the `.session.lock`, so any held path inside
    /// the dated session directory names the session (#1934).
    fn held_sessions(&self, held: &[PathBuf]) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for id in held.iter().filter_map(|path| held_session_id(path)) {
            if !ids.iter().any(|seen| seen == &id) {
                ids.push(id);
            }
        }
        ids
    }

    /// The sub-agent sessions the runtime holds locked.
    fn related_transcripts(
        &self,
        hints: &super::transcript::Hints<'_>,
        _main: &std::path::Path,
    ) -> Vec<PathBuf> {
        hints
            .open_files()
            .into_iter()
            .filter(|path| {
                let text = path.to_string_lossy();
                path.file_name().is_some_and(|name| name == ".session.lock")
                    && text.contains("/muse/sessions/")
                    && text.contains("/subagent/")
            })
            .filter_map(|lock| Some(lock.parent()?.join("session.jsonl")))
            .collect()
    }
}

/// The runtime beside the `muse` launcher (`muse.real` next to `muse`), when
/// `executable` is that launcher. Any other executable has no boxed runtime.
pub(crate) fn boxed_runtime(executable: &Path) -> Option<PathBuf> {
    if executable.file_name()? != "muse" {
        return None;
    }
    Some(executable.with_file_name("muse.real"))
}

/// `arguments` with Muse's shell sandbox disabled, unless already disabled.
/// The flag is an option, so it goes before any trailing `resume <id>`
/// subcommand, never after it.
pub(crate) fn boxed_arguments(mut arguments: Vec<String>) -> Vec<String> {
    if !arguments.iter().any(|argument| {
        argument == "--disable-sandbox" || argument.starts_with("--disable-sandbox=")
    }) {
        let at = if arguments.len() >= 2 && arguments[arguments.len() - 2] == "resume" {
            arguments.len() - 2
        } else {
            arguments.len()
        };
        arguments.insert(at, "--disable-sandbox".to_owned());
    }
    arguments
}

/// Muse's journal for `hints`: `<sessions>/YYYY/MM/DD/<session>/session.jsonl`, `<sessions>`
/// being `$XDG_DATA_HOME/muse/sessions` (default `~/.local/share/muse/sessions`). Muse's runtime
/// process holds its session's `.session.lock` open for as long as it runs, so the lock it holds
/// names the session even when the record has no session id (Muse reports none to Herdr); a
/// sub-agent's session, under `subagent/`, is not the agent's own. With no process to ask, the
/// session id names the directory.
fn transcript_path(hints: &super::transcript::Hints<'_>) -> Option<PathBuf> {
    let held: Vec<PathBuf> = hints
        .open_files()
        .into_iter()
        .filter(|path| own_session_lock(path))
        .filter_map(|lock| Some(lock.parent()?.join("session.jsonl")))
        .filter(|path| path.is_file())
        .collect();
    if let Some(session) = hints.session {
        if let Some(path) = held.iter().find(|path| {
            path.parent()
                .and_then(|dir| dir.file_name())
                .is_some_and(|name| name == session)
        }) {
            return Some(path.clone());
        }
    }
    if let Some(path) = super::transcript::newest(held) {
        return Some(path);
    }
    let session = hints
        .session
        .filter(|value| !value.is_empty() && !value.contains('/'))?;
    let data = hints
        .environment("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| hints.home.map(|home| home.join(".local/share")))?;
    super::transcript::find_in_dated_tree(&data.join("muse/sessions"), 60, &|entry| {
        let journal = entry.join("session.jsonl");
        (entry.file_name().is_some_and(|name| name == session) && journal.is_file())
            .then_some(journal)
    })
}

/// The session a held path belongs to: the directory name four components
/// under `muse/sessions/` (`<year>/<month>/<day>/<id>/...`, or the session
/// directory itself held open). A sub-agent's session under `subagent/`
/// is not the agent's own (#1934).
pub(crate) fn held_session_id(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    if !text.contains("/muse/sessions/") || text.contains("/subagent/") {
        return None;
    }
    let parts: Vec<&str> = text.split('/').collect();
    let at = parts.iter().position(|part| *part == "sessions")?;
    parts
        .get(at + 4)
        .filter(|id| !id.is_empty())
        .map(|id| (*id).to_owned())
}

/// Whether `path` is the lock of a Muse session of the agent's own: `.session.lock` under
/// `muse/sessions/`, not a sub-agent's session under `subagent/`.
fn own_session_lock(path: &Path) -> bool {
    let text = path.to_string_lossy();
    path.file_name().is_some_and(|name| name == ".session.lock")
        && text.contains("/muse/sessions/")
        && !text.contains("/subagent/")
}

/// Every record a journal line holds: the line itself when it is a record, and the records its
/// transaction frame wraps (as JSON text under `children[].record_json`).
fn records(line: &[u8]) -> Vec<serde_json::Value> {
    let Ok(frame) = serde_json::from_slice::<serde_json::Value>(line) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(children) = frame["children"].as_array() {
        for child in children {
            if let Some(record) = child["record_json"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
            {
                out.push(record);
            }
        }
    }
    if frame.get("payload_type").is_some() {
        out.push(frame);
    }
    out
}

/// The model Muse recorded in its session journal: the first `model_id` in
/// journal order, which the session's own opening records carry before any
/// provider route id appears (#1340 agent-model-unknown).
pub(crate) fn transcript_model(lines: &[&[u8]]) -> Option<String> {
    use serde_json::Value;
    for line in lines {
        for record in records(line) {
            for candidate in [
                record.pointer("/payload/record/model_id"),
                record.pointer("/payload/payload/session_metadata/model_id"),
                record.pointer("/payload/session_metadata/model_id"),
                record.get("model_id"),
            ] {
                if let Some(model) = candidate
                    .and_then(Value::as_str)
                    .filter(|model| !model.is_empty())
                {
                    return Some(model.to_owned());
                }
            }
        }
    }
    None
}

/// Read Muse's journal records (`recorded_at` in microseconds). Run events say what the model
/// does: a provider request configured is a request sent; a response created, reasoning, an
/// assistant message, and committed tool calls are output. `tool_batch.effect.started` and
/// `.terminal` bracket each tool call; a call whose task was linked as a background stream does not
/// hold the turn. A user intent accepted, or a top-level turn started, opens a turn.
fn read_transcript(lines: &[&[u8]], activity: &mut super::transcript::Activity) {
    use super::transcript::{ToolCall, ToolLimit};
    use serde_json::Value;
    let mut calls: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let mut background: BTreeSet<String> = BTreeSet::new();
    let mut open: Vec<(ToolCall, String)> = Vec::new();
    // #2838: the HTTP status a run's newest stream failure named, by
    // the run it belongs to, for that run's failed terminal -- until
    // the run moves on past it, below.
    let mut task_status: BTreeMap<String, u64> = BTreeMap::new();
    for line in lines {
        for record in records(line) {
            let Some(at) = record["recorded_at"].as_f64().map(|micros| micros / 1e6) else {
                continue;
            };
            let payload_type = record["payload_type"].as_str().unwrap_or_default();
            let payload = &record["payload"];
            // A new request, model output, or a tool effect in the same
            // run means an earlier stream failure was retried past:
            // its status must not name a later failure of that run.
            // Bookkeeping and the failure's own records
            // (`model_failure_terminal_intent`, the task's `failed`,
            // usage samples) clear nothing.
            let progress = match payload_type {
                "tool_batch.effect.started" | "tool_batch.effect.terminal" => true,
                "runtime.session" if payload["kind"] == "run" => matches!(
                    payload["event"]["kind"].as_str().unwrap_or_default(),
                    "provider_request_options_configured"
                        | "model_request_configured"
                        | "model_response_created"
                        | "model_completed"
                        | "reasoning_summary_delta"
                        | "reasoning_committed"
                        | "reasoning_summary_committed"
                        | "assistant_message_committed"
                        | "assistant_tool_calls_committed"
                        | "top_level_turn_started"
                ),
                _ => false,
            };
            if progress {
                if let Some(run) = payload["run_id"].as_str() {
                    task_status.remove(run);
                }
            }
            match payload_type {
                "runtime.session" if payload["kind"] == "run" => {
                    let event = &payload["event"];
                    let kind = event["kind"].as_str().unwrap_or_default();
                    match kind {
                        "provider_request_options_configured" | "model_request_configured" => {
                            activity.request(at);
                        }
                        "model_response_created" | "model_completed" => activity.output(at, kind),
                        "reasoning_summary_delta"
                        | "reasoning_committed"
                        | "reasoning_summary_committed" => activity.output(at, "reasoning"),
                        "assistant_message_committed" => activity.output(at, "assistant text"),
                        "assistant_tool_calls_committed" => {
                            for call in event["tool_calls"].as_array().into_iter().flatten() {
                                let name = call["name"].as_str().unwrap_or("tool").to_owned();
                                let arguments = call["args"]
                                    .as_str()
                                    .and_then(|text| serde_json::from_str(text).ok())
                                    .unwrap_or(Value::Null);
                                for key in ["call_id", "id"] {
                                    if let Some(id) = call[key].as_str() {
                                        calls.insert(
                                            id.to_owned(),
                                            (name.clone(), arguments.clone()),
                                        );
                                    }
                                }
                            }
                            activity.output(at, "tool call");
                        }
                        "task_stream_linked" if event["execution_mode"] == "background" => {
                            if let Some(task) = event["task_id"].as_str() {
                                background.insert(task.to_owned());
                            }
                            activity.bookkeeping(at, kind);
                        }
                        "top_level_turn_started" => activity.prompt(at),
                        // #2523: a run that ended `failed` (a model call chain that ran out of
                        // attempts, a transport error) ends the turn with no reply.
                        "terminal" if event["terminal"] == "failed" => {
                            open.clear();
                            let reason = event["reason"].as_str().unwrap_or_default();
                            // #2838: the task status record of this run
                            // names the HTTP status its reason may not;
                            // another run's status never correlates, and
                            // a status the terminal itself names wins.
                            let correlated = payload["run_id"]
                                .as_str()
                                .and_then(|run| task_status.remove(run));
                            activity.turn_failed(super::transcript::TurnError {
                                at,
                                status: api_error_status(reason).or(correlated),
                                kind: Some("failed".to_owned()),
                                transient: event["failure_retryable"].as_bool(),
                                detail: super::transcript::TurnError::short(reason),
                            });
                        }
                        "terminal" => {
                            open.clear();
                            if let Some(run) = payload["run_id"].as_str() {
                                task_status.remove(run);
                            }
                            let outcome = event["terminal"]
                                .as_str()
                                .filter(|v| !v.is_empty())
                                .unwrap_or("completed");
                            activity.event(at, "turn complete");
                            activity.turn_ended(at, outcome);
                        }
                        _ => activity.bookkeeping(at, if kind.is_empty() { "run" } else { kind }),
                    }
                }
                // #2838: a `stream_failed` task status record's
                // external-attempt facet carries the HTTP status of
                // that failure, keyed by the payload's run id for the
                // run terminal that follows. Only that phase records
                // one: a facet on any other phase is no failure, a
                // reopened stream is a retry past the last failure,
                // and a newer stream failure naming no status leaves
                // no status to report.
                "runtime.session" if payload["kind"] == "task" => {
                    let event = &payload["event"];
                    if event["kind"] == "status" {
                        if let Some(run) = payload["run_id"].as_str() {
                            match event["details"]["phase"].as_str() {
                                Some("stream_failed") => {
                                    let status = event["details"]["facets"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .filter(|facet| facet["kind"] == "external_attempt")
                                        .filter_map(|facet| facet["http_status"].as_u64())
                                        .rfind(|status| (100..=599).contains(status));
                                    match status {
                                        Some(status) => {
                                            task_status.insert(run.to_owned(), status);
                                        }
                                        None => {
                                            task_status.remove(run);
                                        }
                                    }
                                }
                                Some("opening_stream") => {
                                    task_status.remove(run);
                                }
                                _ => {}
                            }
                        }
                    }
                    activity.bookkeeping(at, payload_type);
                }
                // #2838: the per-run model configuration, never a provider
                // route id another record kind names.
                "run.model.configured" => {
                    if let Some(model) = payload["record"]["model_id"]
                        .as_str()
                        .filter(|model| !model.is_empty())
                    {
                        activity.latest_model = Some(model.to_owned());
                    }
                    activity.bookkeeping(at, payload_type);
                }
                "runtime.user_intent.accepted" => activity.prompt(at),
                "tool_batch.effect.started" => {
                    let effect = &payload["record"];
                    let id = effect["call_id"].as_str().unwrap_or_default().to_owned();
                    let task = effect["task_id"].as_str().unwrap_or_default().to_owned();
                    let (name, arguments) = calls.get(&id).cloned().unwrap_or_else(|| {
                        (
                            effect["tool_name"].as_str().unwrap_or("tool").to_owned(),
                            Value::Null,
                        )
                    });
                    let limit = ["timeout_ms", "yield_time_ms"]
                        .iter()
                        .filter_map(|key| arguments[*key].as_f64())
                        .fold(None, |most: Option<f64>, ms| {
                            Some(most.map_or(ms, |most| most.max(ms)))
                        })
                        .map_or(ToolLimit::None, |ms| ToolLimit::Explicit(ms / 1000.0));
                    let command = arguments["command"]
                        .as_str()
                        .or_else(|| arguments["description"].as_str())
                        .or_else(|| arguments["path"].as_str())
                        .or_else(|| arguments["objective"].as_str())
                        .map(str::to_owned);
                    open.push((
                        ToolCall {
                            id,
                            name,
                            command,
                            started_at: at,
                            limit,
                        },
                        task,
                    ));
                    activity.event(at, "tool started");
                }
                "tool_batch.effect.terminal" => {
                    let id = payload["record"]["call_id"].as_str().unwrap_or_default();
                    open.retain(|(call, _)| call.id != id);
                    activity.event(at, "tool result");
                    if open.is_empty() {
                        activity.request(at);
                    }
                }
                _ => activity.bookkeeping(at, payload_type),
            }
        }
    }
    activity.set_open_tools(
        open.into_iter()
            .map(|(mut call, task)| {
                if background.contains(&task) {
                    call.limit = ToolLimit::Background;
                }
                call
            })
            .collect(),
    );
}

/// One row of Muse's terminals panel an exit would stop (#2838
/// agentctl-model-failure-idle): a `running` background shell, a
/// `watching` monitor, a live sub-agent, an unrecognised non-finished
/// row, or the collapsed `+N` row whose items the panel does not name.
/// Shells stay distinct because only a shell should leave a process
/// under the harness: a monitor or sub-agent runs inside it, so one
/// with no shell in the tree is live work, never a phantom shell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackgroundKind {
    /// A `running` background shell.
    Shell,
    /// A `watching` monitor, inside the harness.
    Monitor,
    /// A live sub-agent (`◇ counter ·3  shared · …  0s`), inside the
    /// harness and carrying no state word.
    Subagent,
    /// A row in no recorded shape and not finished: never counted as
    /// proved live work, but a restart fails closed on it rather than
    /// dropping whatever it is silently.
    Unknown,
    /// A collapsed `+N` row: neither names nor states are shown, so it
    /// is never counted as proved live work, but a restart must not
    /// drop it silently either.
    Unnamed,
}

/// A named (or, for a collapsed row, explicitly unnamed) panel item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackgroundItem {
    /// Whether the row is a shell, a monitor, or collapsed.
    pub kind: BackgroundKind,
    /// The row's title, or the collapsed row's own description.
    pub name: String,
}

impl BackgroundItem {
    /// The item as a refusal, restart report, or re-arm notice names it.
    #[must_use]
    pub fn label(&self) -> String {
        match self.kind {
            BackgroundKind::Shell => format!("{} (running shell)", self.name),
            BackgroundKind::Monitor => format!("{} (watching monitor)", self.name),
            BackgroundKind::Subagent => format!("{} (live sub-agent)", self.name),
            BackgroundKind::Unknown => {
                format!("{} (unrecognised panel item, state not shown)", self.name)
            }
            BackgroundKind::Unnamed => self.name.clone(),
        }
    }
}

/// A panel row's trailing elapsed time: `0s`, `1m 21s`, `39h 14m 00s`.
fn panel_duration(field: &str) -> bool {
    !field.is_empty()
        && field.split_whitespace().all(|part| {
            part.strip_suffix(['d', 'h', 'm', 's'])
                .is_some_and(|count| {
                    !count.is_empty()
                        && count
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || byte == b'.')
                        && count.bytes().any(|byte| byte.is_ascii_digit())
                })
        })
}

/// Parse one panel row: `├ ◈ Sleep 20 between steps  running   19s`,
/// `└ ◆ Watch a gate  watching  1h 00m 00s`, the recorded sub-agent row
/// `└ ◇ counter ·3  shared · Run the shell command …  0s`
/// (testdata/muse-busy/muse-subagent-panel.txt), or `└ +2`.
///
/// Fields are double-space separated and the row is read from the
/// right: after the trailing duration, the last field alone is the
/// state, so a title carrying its own double-space `running` field
/// before a `watching` (or finished) state is a title, not a shell.
/// The recorded finished shape (`ran 18s, exit 0`) is no item, and it
/// wins over every other shape. Anything else is kept as
/// [`BackgroundKind::Unknown`]: not proved live, so the watcher never
/// counts it, but a restart refuses on it rather than exit past a row
/// this read does not know.
fn background_item(row: &str) -> Option<BackgroundItem> {
    let row = row.trim_start();
    let row = row.strip_prefix(['├', '└', '│'])?.trim_start();
    if let Some(count) = row.strip_prefix('+') {
        let count = count.trim();
        if !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(BackgroundItem {
                kind: BackgroundKind::Unnamed,
                name: format!(
                    "+{count} more panel item(s) the panel does not name (state not shown)"
                ),
            });
        }
    }
    let mut fields: Vec<&str> = row
        .split("  ")
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .collect();
    let elapsed = fields.last().is_some_and(|field| panel_duration(field));
    if elapsed {
        fields.pop();
    }
    let last = fields.last().copied()?;
    if last.starts_with("ran ") && last.contains(", exit ") {
        return None;
    }
    let named = |fields: &[&str]| {
        let name = fields.join("  ");
        let name = name
            .trim_start_matches(['◆', '◇', '◈', '●', '○'])
            .trim()
            .to_owned();
        if name.is_empty() {
            "(unnamed panel item)".to_owned()
        } else {
            name
        }
    };
    // A sub-agent carries no state word: its first field ends in the
    // child index (`counter ·3`), the next names how it shares the
    // checkout before its objective (`shared · …`), and it shows an
    // elapsed time. Read before the state words, so an objective
    // ending in one is still the sub-agent's.
    let subagent = elapsed
        && fields.len() >= 2
        && named(&fields[..1])
            .rsplit_once(" ·")
            .is_some_and(|(name, index)| {
                !name.trim().is_empty()
                    && !index.is_empty()
                    && index.bytes().all(|byte| byte.is_ascii_digit())
            })
        && fields[1].split_once(" · ").is_some_and(|(sharing, _)| {
            !sharing.is_empty() && !sharing.contains(char::is_whitespace)
        });
    if subagent {
        return Some(BackgroundItem {
            kind: BackgroundKind::Subagent,
            name: named(&fields),
        });
    }
    let kind = match last {
        "running" => BackgroundKind::Shell,
        "watching" => BackgroundKind::Monitor,
        _ => {
            return Some(BackgroundItem {
                kind: BackgroundKind::Unknown,
                name: named(&fields),
            });
        }
    };
    Some(BackgroundItem {
        kind,
        name: named(&fields[..fields.len() - 1]),
    })
}

/// The proved-live items of `items` as one count phrase (`1 background
/// shell`, `2 background monitors`, joined by `and`), or `None`
/// when none is proved live. Collapsed and unrecognised rows never
/// count: their state is not shown.
#[must_use]
pub fn background_summary(items: &[BackgroundItem]) -> Option<String> {
    let count = |kind: BackgroundKind, noun: &str| {
        let items = items.iter().filter(|item| item.kind == kind).count();
        (items > 0).then(|| {
            format!(
                "{items} background {noun}{}",
                if items == 1 { "" } else { "s" }
            )
        })
    };
    let parts: Vec<String> = [
        count(BackgroundKind::Shell, "shell"),
        count(BackgroundKind::Monitor, "monitor"),
        count(BackgroundKind::Subagent, "sub-agent"),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" and "))
}

/// Background items Muse lists in its terminals panel, drawn between the editor's
/// bottom rule and the footer while any exist: `main · ↓ to select`, then one row per terminal,
/// `├ ◈ Sleep 20 between steps  running   19s`, a monitor's `watching`
/// row, a sub-agent's stateless row, and `ran 18s, exit 0` once a
/// shell finished.
///
/// Only the live panel counts (#1942): the panel block must sit at the
/// bottom of the screen, under its `main · ` header — at most a few
/// footer or notice rows below it, blank rows aside. A panel in
/// scrollback — an earlier turn's terminals, still saying running after
/// they finished — is history, not state.
#[must_use]
pub fn background_items(screen: &str) -> Vec<BackgroundItem> {
    let lines: Vec<&str> = screen.lines().collect();
    let panel_row = |line: &str| {
        let line = line.trim_start();
        line.starts_with('├') || line.starts_with('└') || line.starts_with('│')
    };
    // Find the last panel row, tolerating a wrapped footer or a notice
    // row below the panel (at most three non-blank rows under it).
    let mut cursor = lines.len();
    let mut below = 0;
    while cursor > 0 {
        let line = lines[cursor - 1].trim();
        if line.is_empty() {
            cursor -= 1;
            continue;
        }
        if panel_row(line) {
            break;
        }
        below += 1;
        if below > 3 {
            return Vec::new();
        }
        cursor -= 1;
    }
    let mut rows = Vec::new();
    while cursor > 0 && panel_row(lines[cursor - 1]) {
        rows.push(lines[cursor - 1]);
        cursor -= 1;
    }
    if rows.is_empty() || cursor == 0 || !lines[cursor - 1].trim_start().starts_with("main · ") {
        return Vec::new();
    }
    rows.reverse();
    rows.iter().filter_map(|row| background_item(row)).collect()
}

/// Live background work in the panel as a count phrase. A Muse that
/// ended its turn waiting on a shell, a monitor, or a sub-agent, as a
/// goal turn often does between steps, has not stopped without a
/// verdict (#678 muse-bridge-latency, #2838
/// agentctl-model-failure-idle). `None` when nothing is proved live.
#[must_use]
pub fn background_work(screen: &str) -> Option<String> {
    background_summary(&background_items(screen))
}

/// The pre-#1942 read: any panel below the editor's bottom rule, however
/// far above the screen's bottom it sits. Kept for the conservative case
/// (no process sample, or a live tool under the harness), where dropping
/// a count the strict read misses would misread busy as idle.
#[must_use]
pub fn background_items_wide(screen: &str) -> Vec<BackgroundItem> {
    let lines: Vec<&str> = screen.lines().collect();
    let Some(bottom) = lines.iter().rposition(|line| {
        let line = line.trim();
        line.chars().count() >= 8 && line.chars().all(|c| matches!(c, '─' | '━' | '═'))
    }) else {
        return Vec::new();
    };
    lines[bottom + 1..]
        .iter()
        .skip_while(|line| !line.trim_start().starts_with("main · "))
        .skip(1)
        .take_while(|line| {
            let line = line.trim_start();
            line.starts_with('├') || line.starts_with('└')
        })
        .filter_map(|line| background_item(line))
        .collect()
}

/// [`background_items_wide`] as a count phrase.
#[must_use]
pub fn background_work_wide(screen: &str) -> Option<String> {
    background_summary(&background_items_wide(screen))
}

/// Muse's journal, read forward from a point fixed before a prompt is submitted, for the proof
/// that Muse accepted that prompt (#678 muse-bridge-latency).
///
/// Muse writes `runtime.user_intent.accepted`, with the prompt's exact text, the moment it takes
/// a submitted or steered prompt, while it may draw the user turn only seconds later, after the
/// tool call in flight. A steer Muse refuses (`! steer failed: ...`, the prompt put back in the
/// editor) writes no such record.
#[derive(Debug)]
pub(crate) struct JournalWatch {
    path: PathBuf,
    offset: u64,
    carry: Vec<u8>,
}

/// The most journal bytes one [`JournalWatch::accepted`] call reads; a turn writes far less
/// between two polls.
const JOURNAL_READ_LIMIT: u64 = 16 * 1024 * 1024;

impl JournalWatch {
    /// Start watching the journal of the Muse runtime under process `pid` (the launcher or the
    /// runtime itself) at its current end. `None` when no journal can be found.
    pub(crate) fn start(pid: u32) -> Option<Self> {
        let home = super::home();
        let path = transcript_path(&super::transcript::Hints {
            session: None,
            cwd: None,
            home: home.as_deref(),
            pid: Some(pid),
            proc: Some(&crate::work_state::LinuxProc),
        })?;
        Self::at_end(path)
    }

    /// Start watching `path` at its current end.
    pub(crate) fn at_end(path: PathBuf) -> Option<Self> {
        let offset = std::fs::metadata(&path).ok()?.len();
        Some(Self {
            path,
            offset,
            carry: Vec::new(),
        })
    }

    /// Whether the journal, since the watch started, records `prompt` as a user intent Muse
    /// accepted. Text is compared with runs of whitespace collapsed, as the screen proofs do.
    pub(crate) fn accepted(&mut self, prompt: &str) -> bool {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return false;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut chunk = Vec::new();
        let Ok(read) = file.take(JOURNAL_READ_LIMIT).read_to_end(&mut chunk) else {
            return false;
        };
        self.offset += read as u64;
        self.carry.extend_from_slice(&chunk);
        let Some(end) = self.carry.iter().rposition(|byte| *byte == b'\n') else {
            return false;
        };
        let complete: Vec<u8> = self.carry.drain(..=end).collect();
        let wanted = collapse(prompt);
        complete
            .split(|byte| *byte == b'\n')
            .filter(|line| {
                line.windows(ACCEPTED.len())
                    .any(|window| window == ACCEPTED.as_bytes())
            })
            .flat_map(records)
            .any(|record| {
                record["payload_type"] == ACCEPTED && accepted_text(&record) == Some(wanted.clone())
            })
    }
}

/// The most journal bytes, from its end, that [`journal_took_prompt`] reads.
const TOOK_PROMPT_TAIL: u64 = 8 * 1024 * 1024;

/// How Muse's journal at `path` shows that it took `prompt` as an accepted user
/// intent at or after `since` (Unix seconds), or `None` when it does not (#1882
/// agentctl-false-failed-deliveries). The post-hoc form of [`JournalWatch`]: where
/// the watch reads forward from a point fixed before submission, this scans the
/// journal's tail for an accepted record of the prompt written since the drain
/// claimed it. Muse writes the record the moment it takes a submitted or steered
/// prompt, including one it only queues or absorbs mid-turn, so a `/compact` or a
/// mid-turn steer the screen never drew as a user turn is still proved here.
pub(crate) fn journal_took_prompt(
    path: &std::path::Path,
    prompt: &str,
    since: f64,
) -> Option<&'static str> {
    let wanted = collapse(prompt);
    if wanted.is_empty() {
        return None;
    }
    let lines = super::transcript::tail_lines(path, TOOK_PROMPT_TAIL).ok()?;
    for line in &lines {
        for record in records(line) {
            if record["payload_type"] != ACCEPTED {
                continue;
            }
            let at = record["recorded_at"].as_f64().map(|micros| micros / 1e6);
            if at.is_none_or(|at| at < since) {
                continue;
            }
            if accepted_text(&record).is_some_and(|text| text == wanted) {
                return Some(
                    "Muse's journal records the prompt accepted (runtime.user_intent.accepted)",
                );
            }
        }
    }
    None
}

/// The journal record of a user intent Muse accepted.
const ACCEPTED: &str = "runtime.user_intent.accepted";

/// The text of an accepted user intent, its text blocks joined, whitespace collapsed.
fn accepted_text(record: &serde_json::Value) -> Option<String> {
    let messages = record["payload"]["model_messages"].as_array()?;
    let text: Vec<&str> = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["kind"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    (!text.is_empty()).then(|| collapse(&text.join("\n")))
}

/// Words separated by single spaces.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The HTTP status a Muse failure reason names as `API error NNN` (`model failed after 2 attempts:
/// API error 503 ...`), when it names one.
fn api_error_status(reason: &str) -> Option<u64> {
    let rest = reason.split("API error ").nth(1)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (digits.len() == 3).then(|| digits.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::super::transcript::{Activity, Hints, ToolLimit};
    use super::*;

    #[test]
    fn boxed_launch_runs_the_runtime_with_its_sandbox_disabled() {
        // #1583: the launcher dies on seteuid inside a userns box; the runtime
        // beside it runs, with the shell sandbox off (the box is the sandbox).
        assert_eq!(
            boxed_runtime(Path::new("/opt/muse_code/muse")).as_deref(),
            Some(Path::new("/opt/muse_code/muse.real"))
        );
        assert_eq!(boxed_runtime(Path::new("/opt/muse_code/muse.real")), None);
        assert_eq!(boxed_runtime(Path::new("/usr/bin/other")), None);
        assert_eq!(
            boxed_arguments(vec!["--trust-workspace".to_owned()]),
            ["--trust-workspace", "--disable-sandbox"]
        );
        assert_eq!(
            boxed_arguments(vec!["--disable-sandbox".to_owned()]),
            ["--disable-sandbox"]
        );
        assert_eq!(
            boxed_arguments(vec!["--disable-sandbox=true".to_owned()]),
            ["--disable-sandbox=true"]
        );
        assert_eq!(
            boxed_arguments(vec![
                "--model".to_owned(),
                "m".to_owned(),
                "resume".to_owned(),
                "id-1".to_owned()
            ]),
            ["--model", "m", "--disable-sandbox", "resume", "id-1"]
        );
    }

    const FIXTURE: &str = include_str!("../../testdata/transcripts/muse.jsonl");
    /// 2026-10-27T10:00:00Z, the fixture's first entry.
    const T0: f64 = 1_793_095_200.0;

    fn read_text(text: &str, lines: usize) -> Activity {
        let all: Vec<&[u8]> = text.lines().map(str::as_bytes).collect();
        let mut activity = Activity::default();
        read_transcript(&all[..lines.min(all.len())], &mut activity);
        activity
    }

    #[test]
    fn a_run_that_ended_failed_ends_the_turn_on_its_reason() {
        // #2523: Muse records the turn's end as a run `terminal` event; `failed` carries why.
        let run = |micros: u64, event: &str| {
            format!(
                r#"{{"recorded_at":{micros},"payload_type":"runtime.session","payload":{{"kind":"run","event":{event}}}}}"#
            )
        };
        let failed = [
            run(1_795_338_000_000_000, r#"{"kind":"model_request_configured"}"#),
            run(
                1_795_338_060_000_000,
                r#"{"kind":"terminal","terminal":"failed","reason":"model failed after 2 attempts: API error 503 [request_id=r1]: The backend is temporarily unavailable"}"#,
            ),
        ]
        .join("\n");
        let activity = read_text(&failed, 10);
        let error = activity
            .turn_error
            .expect("a failed run ends the turn on an error");
        assert_eq!(error.at, 1_795_338_060.0);
        assert_eq!(error.status, Some(503));
        assert_eq!(error.kind.as_deref(), Some("failed"));
        assert!(error
            .detail
            .starts_with("model failed after 2 attempts: API error 503"));
        assert_eq!(activity.request_since, None);
        // A transport failure names no status; a completed or cancelled run is no error.
        let transport = run(
            1_795_338_060_000_000,
            r#"{"kind":"terminal","terminal":"failed","reason":"transport error: error sending request"}"#,
        );
        assert_eq!(
            read_text(&transport, 10).turn_error.and_then(|e| e.status),
            None
        );
        for terminal in ["completed", "cancelled"] {
            let line = run(
                1_795_338_060_000_000,
                &format!(r#"{{"kind":"terminal","terminal":"{terminal}","reason":null}}"#),
            );
            assert_eq!(read_text(&line, 10).turn_error, None, "{terminal}");
        }
        assert_eq!(api_error_status("API error 504 [x]"), Some(504));
        assert_eq!(api_error_status("API error 50"), None);
    }

    #[test]
    fn a_withdrawn_model_failure_is_a_turn_error_until_the_next_prompt() {
        // #2838 agentctl-model-failure-idle: the recorded journal shape of a
        // turn whose model does not exist (synthetic fixture): a model
        // request, the task stream failure, then the run terminal `failed`.
        const JOURNAL: &str = include_str!("../../testdata/muse-journal-model-failed.jsonl");
        let ended = read_text(JOURNAL, 7);
        let error = ended
            .turn_error
            .expect("the failed run terminal ends the turn on an error");
        assert_eq!(error.at, 1_797_000_001.552);
        // #2838 P1d: the HTTP status comes from run-a's task status
        // record (its reason names none), the retryable flag from the
        // run terminal.
        assert_eq!(error.status, Some(404));
        assert_eq!(error.transient, Some(false));
        assert_eq!(error.kind.as_deref(), Some("failed"));
        assert!(
            error
                .detail
                .starts_with("model `model-a` does not exist or you lack access"),
            "{}",
            error.detail
        );
        assert_eq!(ended.request_since, None);
        // The next accepted prompt puts the failure behind the agent.
        let recovered = read_text(JOURNAL, 12);
        assert_eq!(recovered.turn_error, None);
        assert_eq!(recovered.prompt_at, Some(1_797_000_010.2));
        // Another run's task status never correlates: the same window
        // with the task records under run-b leaves the status unnamed.
        let other = JOURNAL.replace(
            r#""kind":"task","run_id":"run-a""#,
            r#""kind":"task","run_id":"run-b""#,
        );
        let error = read_text(&other, 7).turn_error.unwrap();
        assert_eq!(error.status, None);
        assert_eq!(error.transient, Some(false));
        // A truncated window that lost the task record still ends the
        // turn on the terminal alone.
        let lines: Vec<&str> = JOURNAL.lines().collect();
        let tail = read_text(&lines[6..7].join("\n"), 10);
        assert_eq!(tail.turn_error.unwrap().status, None);
        assert_eq!(tail.request_since, None);
    }

    #[test]
    fn a_retried_stream_failure_never_names_a_later_failure() {
        // #2838: only a `stream_failed` phase records a status, the
        // run moving on past it drops it, and the terminal's own
        // `API error NNN` wins over a correlated one.
        let at = |step: u64| 1_797_000_000_000_000 + step * 1_000_000;
        let run = |step: u64, event: serde_json::Value| {
            serde_json::json!({"recorded_at": at(step),
                "payload_type": "runtime.session",
                "payload": {"kind": "run", "run_id": "run-a", "event": event}})
            .to_string()
        };
        let task = |step: u64, phase: &str, status: Option<u64>| {
            let facets: Vec<serde_json::Value> = status
                .map(|status| {
                    serde_json::json!({"kind": "external_attempt",
                        "operation": "open_stream", "http_status": status})
                })
                .into_iter()
                .collect();
            serde_json::json!({"recorded_at": at(step),
                "payload_type": "runtime.session",
                "payload": {"kind": "task", "run_id": "run-a", "task_id": "task-a",
                    "event": {"kind": "status", "task_id": "task-a",
                        "details": {"phase": phase, "facets": facets}}}})
            .to_string()
        };
        let failed = |step: u64, reason: &str| {
            run(
                step,
                serde_json::json!({"kind": "terminal", "terminal": "failed",
                    "reason": reason}),
            )
        };
        let status = |lines: Vec<String>| {
            read_text(&lines.join("\n"), 10)
                .turn_error
                .expect("the run ended failed")
                .status
        };
        let unnamed = "transport error: error sending request";
        // A facet on a phase that is no failure records nothing.
        for phase in ["opening_stream", "waiting"] {
            assert_eq!(
                status(vec![task(0, phase, Some(429)), failed(1, unnamed)]),
                None,
                "{phase}"
            );
        }
        // The terminal's own status beats the correlated 429, a
        // newer stream failure replaces it, and one naming no
        // status leaves none.
        assert_eq!(
            status(vec![
                task(0, "stream_failed", Some(429)),
                failed(1, "model failed: API error 500 [request_id=r1]"),
            ]),
            Some(500)
        );
        assert_eq!(
            status(vec![
                task(0, "stream_failed", Some(429)),
                task(1, "stream_failed", Some(500)),
                failed(2, unnamed),
            ]),
            Some(500)
        );
        assert_eq!(
            status(vec![
                task(0, "stream_failed", Some(429)),
                task(1, "stream_failed", None),
                failed(2, unnamed),
            ]),
            None
        );
        // A reopened stream, a new request, model output, or a tool
        // effect is the run moving on: a later unnamed failure
        // reports no status, not the retried 429.
        assert_eq!(
            status(vec![
                task(0, "stream_failed", Some(429)),
                task(1, "opening_stream", None),
                failed(2, unnamed),
            ]),
            None
        );
        for kind in [
            "provider_request_options_configured",
            "model_request_configured",
            "model_response_created",
            "model_completed",
            "reasoning_summary_delta",
            "reasoning_committed",
            "reasoning_summary_committed",
            "assistant_message_committed",
            "assistant_tool_calls_committed",
            "top_level_turn_started",
        ] {
            assert_eq!(
                status(vec![
                    task(0, "stream_failed", Some(429)),
                    run(1, serde_json::json!({"kind": kind})),
                    failed(2, unnamed),
                ]),
                None,
                "{kind}"
            );
        }
        let tool = serde_json::json!({"recorded_at": at(1),
            "payload_type": "tool_batch.effect.started",
            "payload": {"kind": "tool_batch_effect", "run_id": "run-a",
                "record": {"call_id": "call-1", "task_id": "task-b",
                    "tool_name": "shell"}}})
        .to_string();
        assert_eq!(
            status(vec![
                task(0, "stream_failed", Some(429)),
                tool,
                failed(2, unnamed),
            ]),
            None
        );
        // The failure's own records clear nothing, as the fixture's
        // 404 above also shows.
        for kind in ["model_failure_terminal_intent", "resource_usage_sampled"] {
            assert_eq!(
                status(vec![
                    task(0, "stream_failed", Some(429)),
                    run(1, serde_json::json!({"kind": kind})),
                    failed(2, unnamed),
                ]),
                Some(429),
                "{kind}"
            );
        }
    }

    #[test]
    fn the_latest_model_is_the_last_per_run_configuration() {
        // #2838: launch capture keeps the first model; the tail's latest
        // is the last run.model.configured, framed or not, and a
        // provider route id in another record kind never replaces it.
        let configured = |micros: u64, model: &str| {
            format!(
                r#"{{"recorded_at":{micros},"payload_type":"run.model.configured","payload":{{"kind":"run_model","record":{{"model_id":"{model}"}}}}}}"#
            )
        };
        let framed = serde_json::json!({"children": [
            {"record_json": configured(1_797_000_002_000_000, "muse-second-2")}]});
        let text = [
            configured(1_797_000_000_000_000, "muse-first-1"),
            framed.to_string(),
            r#"{"recorded_at":1797000003000000,"payload_type":"runtime.session","payload":{"record":{"model_id":"route-999"}}}"#.to_owned(),
        ]
        .join("\n");
        let lines: Vec<&[u8]> = text.lines().map(str::as_bytes).collect();
        assert_eq!(transcript_model(&lines).as_deref(), Some("muse-first-1"));
        assert_eq!(
            read_text(&text, 10).latest_model.as_deref(),
            Some("muse-second-2")
        );
        assert_eq!(read_text("", 10).latest_model, None);
    }

    #[test]
    fn a_journal_proves_a_prompt_taken_only_by_its_text_after_the_claim() {
        // #1882 agentctl-false-failed-deliveries: Muse records a taken prompt
        // as `runtime.user_intent.accepted` the moment it accepts it, including
        // a mid-turn steer or a queued `/compact` the screen never drew.
        let prompt = "[from lead via agentctl · reply: agentctl send lead]\nShip it.";
        let directory = std::env::temp_dir().join(format!(
            "agentctl-muse-took-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("session.jsonl");
        let accepted = |text: &str, micros: f64| {
            serde_json::json!({"payload_type": "runtime.user_intent.accepted",
                               "recorded_at": micros,
                               "payload": {"model_messages": [
                                   {"content": [{"kind": "text", "text": text}]}]}})
        };
        // 2026-11-08T20:41:45Z in microseconds.
        let at = 1_794_187_305_000_000.0;
        let since = at / 1e6 - 105.0;
        let write = |lines: &[String]| std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        write(&[accepted(prompt, at).to_string()]);
        assert!(journal_took_prompt(&path, prompt, since).is_some());
        // The same record inside a transaction frame counts too.
        let framed = serde_json::json!({"children": [
            {"record_json": accepted(prompt, at).to_string()}]});
        write(&[framed.to_string()]);
        assert!(journal_took_prompt(&path, prompt, since).is_some());
        for record in [
            // Before the claim: an identical older acceptance is not this one.
            accepted(prompt, at - 200_000_000.0),
            // Another prompt, or a different record kind carrying the words.
            accepted("another prompt entirely", at),
            serde_json::json!({"payload_type": "runtime.session", "recorded_at": at,
                               "payload": {"model_messages": [
                                   {"content": [{"kind": "text", "text": prompt}]}]}}),
        ] {
            write(&[record.to_string()]);
            assert_eq!(journal_took_prompt(&path, prompt, since), None, "{record}");
        }
        assert_eq!(
            journal_took_prompt(&directory.join("missing.jsonl"), prompt, since),
            None
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_recorded_model_is_the_opening_session_model() {
        // #1340: the session's opening records carry the friendly model_id;
        // a later provider record naming a route id never replaces it.
        let lines: Vec<&[u8]> = vec![
            br#"{"children":[{"record_json":"{\"payload_type\":\"runtime.session\",\"payload\":{\"record\":{\"model_id\":\"muse-first-1\"}}}"}]}"#,
            br#"{"payload_type":"runtime.session","payload":{"record":{"model_id":"route-999"}}}"#,
        ];
        assert_eq!(transcript_model(&lines).as_deref(), Some("muse-first-1"));
        assert_eq!(transcript_model(&[]), None);
    }

    #[test]
    fn framed_records_bracket_each_tool_call_and_name_its_command() {
        let tool = read_text(FIXTURE, 5).tool.expect("first bash in flight");
        assert_eq!(tool.limit, ToolLimit::Explicit(30.0));
        assert_eq!(tool.command.as_deref(), Some("cargo test -p agentctl"));
        let activity = read_text(FIXTURE, 6);
        assert!(activity.tool.is_none());
        assert_eq!(activity.request_since, Some(T0 + 40.0));
        let activity = read_text(FIXTURE, usize::MAX);
        let tool = activity.tool.clone().expect("second bash in flight");
        assert_eq!(tool.describe(), "bash `python3 scripts/long_check.py`");
        assert!(tool.untimed());
        assert_eq!(tool.started_at, T0 + 45.0);
        assert_eq!(activity.last_output_at, Some(T0 + 44.0));
        assert_eq!(
            activity.last_event.as_deref(),
            Some("resource_usage_sampled")
        );
        assert_eq!(activity.last_event_at, Some(T0 + 600.0));
        assert_eq!(activity.prompt_at, Some(T0));
    }

    #[test]
    fn a_call_on_a_background_stream_does_not_hold_the_turn() {
        let mut text = FIXTURE.to_owned();
        let linked = serde_json::json!({
            "recorded_at": (T0 as u64 + 46) * 1_000_000,
            "payload_type": "runtime.session",
            "payload": {"kind": "run", "event": {
                "kind": "task_stream_linked", "execution_mode": "background", "task_id": "task_2"
            }},
        });
        text.push_str(&format!("{linked}\n"));
        let activity = read_text(&text, usize::MAX);
        assert!(activity.tool.is_none());
        assert_eq!(activity.open_tools, 1);
    }

    #[test]
    fn the_session_the_runtime_holds_locked_is_the_agents_own() {
        let home = crate::turn_state::tests::scratch();
        let root = home.join(".local/share/muse/sessions/2026/10/27");
        let own = root.join("session-own");
        let child = own.join("subagent/session-child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(own.join("session.jsonl"), FIXTURE).unwrap();
        std::fs::write(child.join("session.jsonl"), FIXTURE).unwrap();
        let mut proc = crate::work_state::fake::FakeProc::default();
        proc.spawn(200, 1, 'S', "muse")
            .spawn(201, 200, 'S', "muse.real")
            .open(
                201,
                15,
                &format!("{} (deleted)", own.join(".session.lock").display()),
                None,
            )
            .open(
                201,
                16,
                &child.join(".session.lock").display().to_string(),
                None,
            );
        let hints = Hints {
            session: None,
            cwd: None,
            home: Some(&home),
            pid: Some(200),
            proc: Some(&proc),
        };
        assert_eq!(transcript_path(&hints), Some(own.join("session.jsonl")));
        let hints = Hints {
            session: Some("session-own"),
            pid: None,
            proc: None,
            ..hints
        };
        assert_eq!(transcript_path(&hints), Some(own.join("session.jsonl")));
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn the_journal_watch_sees_only_an_accepted_intent_with_the_prompt_written_after_it_started() {
        let dir =
            std::env::temp_dir().join(format!("agentctl-muse-journal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        let accepted = |text: &str| {
            serde_json::json!({
                "payload_type": "runtime.user_intent.accepted",
                "payload": {"model_messages": [{"content": [{"kind": "text", "text": text}]}]},
            })
            .to_string()
        };
        let prompt = "hold: stop after the current step\nand report";
        // Accepted before the watch started: not this submission.
        std::fs::write(&path, format!("{}\n", accepted(prompt))).unwrap();
        let mut watch = JournalWatch::at_end(path.clone()).unwrap();
        assert!(!watch.accepted(prompt));
        let append = |line: String| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(line.as_bytes()).unwrap();
        };
        // Another prompt, and a steer queued (not an accepted intent) with this one's text.
        append(format!("{}\n", accepted("something else")));
        append(format!(
            "{}\n",
            serde_json::json!({"payload_type": "runtime.session", "payload": {"event": {"kind": "inbox_item_queued", "body": prompt}}})
        ));
        assert!(!watch.accepted(prompt));
        // Half a line is kept until its newline arrives; a transaction frame's children count,
        // and whitespace is compared collapsed.
        let frame = serde_json::json!({"children": [{"record_json": accepted("hold:  stop after the current step and report")}]}).to_string();
        let (head, tail) = frame.split_at(frame.len() / 2);
        append(head.to_owned());
        assert!(!watch.accepted(prompt));
        append(format!("{tail}\n"));
        assert!(watch.accepted(prompt));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn running_terminals_in_the_panel_are_background_work() {
        let rule = "─".repeat(40);
        let footer = "  watermelon-full-preview · xhigh · ~/work/project · Launch overrides";
        let screen = |rows: &str| {
            format!("◆ Finished · Sleep · ✓ · ctrl+o\n{rule}\n❯\n{rule}\n{rows}{footer}\n")
        };
        assert_eq!(
            background_work(&screen(
                "main · ↓ to select\n├ ◈ Sleep ninety seconds  running      1m 21s\n└ ◆ Sleep sixty seconds  running   18s\n"
            ))
            .as_deref(),
            Some("2 background shells")
        );
        assert_eq!(
            background_work(&screen(
                "main · ↓ to select\n└ ◆ Sleep between steps  ran 18s, exit 0      20s\n"
            )),
            None
        );
        assert_eq!(background_work(&screen("")), None);
        // A stale panel in scrollback (#1942): an earlier turn's terminal
        // still says running, but the live screen below it has no panel
        // above its footer, so nothing is counted.
        let stale = format!(
            "◆ Older turn\nmain · ↓ to select\n└ ◆ Sleep  running   19s\n◆ Finished · Sleep · ✓ · ctrl+o\n{rule}\n❯\n{rule}\n{footer}\n"
        );
        assert_eq!(background_work(&stale), None);
        // The reported shape (#1942): the stale panel sits under the
        // editor's rule with no rule after it, and the current screen
        // continues below it. The wide (base) read counts it; the live
        // read does not.
        let reported = format!(
            "◆ Working\n{rule}\n❯\nmain · ↓ to select\n└ ◆ Sleep  running   19s\n◆ Finished the thing\n◆ Another line\n❯\n{footer}\n"
        );
        assert_eq!(
            background_work_wide(&reported).as_deref(),
            Some("1 background shell")
        );
        assert_eq!(background_work(&reported), None);
        // #2838 agentctl-model-failure-idle: a watching monitor is live
        // background work, named apart from shells, and a collapsed row
        // is kept as explicitly unnamed without being counted live.
        let mixed = screen(
            "main · ↓ to select\n├ ◈ Run the gate  running   19s\n├ ◆ Watch a gate  watching  1h 00m 00s\n├ ◆ Old shell  ran 18s, exit 0      20s\n└ +2\n",
        );
        assert_eq!(
            background_items(&mixed)
                .iter()
                .map(BackgroundItem::label)
                .collect::<Vec<_>>(),
            [
                "Run the gate (running shell)".to_owned(),
                "Watch a gate (watching monitor)".to_owned(),
                "+2 more panel item(s) the panel does not name (state not shown)".to_owned(),
            ]
        );
        assert_eq!(
            background_work(&mixed).as_deref(),
            Some("1 background shell and 1 background monitor")
        );
        assert_eq!(
            background_work_wide(&mixed).as_deref(),
            Some("1 background shell and 1 background monitor")
        );
        let monitor_only =
            screen("main · ↓ to select\n└ ◆ Watch build END  watching   39h 14m 00s\n");
        assert_eq!(
            background_work(&monitor_only).as_deref(),
            Some("1 background monitor")
        );
        // A title containing the state word is not a state field.
        assert_eq!(
            background_work(&screen(
                "main · ↓ to select\n└ ◆ watching brief  ran 3s, exit 0\n"
            )),
            None
        );
        // The recorded sub-agent row (muse-subagent-panel.txt), under
        // a parent that has since gone idle: no state word, still live
        // non-shell work in both reads.
        let recorded = include_str!("../../testdata/muse-busy/muse-subagent-panel.txt");
        let row = recorded
            .lines()
            .find(|line| line.starts_with("└ ◇ counter ·3"))
            .unwrap();
        let idle_parent = screen(&format!("main · ↓ to select\n{row}\n"));
        let items = background_items(&idle_parent);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].kind, BackgroundKind::Subagent);
        assert!(
            items[0]
                .label()
                .starts_with("counter ·3  shared · Run the shell command")
                && items[0].label().ends_with("(live sub-agent)"),
            "{}",
            items[0].label()
        );
        assert_eq!(
            background_work(&idle_parent).as_deref(),
            Some("1 background sub-agent")
        );
        assert_eq!(
            background_work_wide(&idle_parent).as_deref(),
            Some("1 background sub-agent")
        );
        // The state is read from the right, before the duration: a
        // title with its own double-space state field keeps it, and a
        // finished row is finished whatever its title says.
        for (rows, labels) in [
            (
                "└ ◆ Keep  running  jobs honest  watching  5s\n",
                vec!["Keep  running  jobs honest (watching monitor)"],
            ),
            (
                "└ ◆ Keep  watching  jobs honest  running  5s\n",
                vec!["Keep  watching  jobs honest (running shell)"],
            ),
            ("└ ◆ Keep  running  jobs  ran 3s, exit 0  20s\n", vec![]),
            (
                "└ ◇ counter ·3  shared · count files  ran 3s, exit 0  5s\n",
                vec![],
            ),
            (
                "└ ◆ Mystery item  paused  5s\n",
                vec!["Mystery item  paused (unrecognised panel item, state not shown)"],
            ),
        ] {
            let screen = screen(&format!("main · ↓ to select\n{rows}"));
            assert_eq!(
                background_items(&screen)
                    .iter()
                    .map(BackgroundItem::label)
                    .collect::<Vec<_>>(),
                labels,
                "{rows}"
            );
        }
        // An unrecognised row is not proved live, so it never counts.
        assert_eq!(
            background_work(&screen(
                "main · ↓ to select\n└ ◆ Mystery item  paused  5s\n"
            )),
            None
        );
        // A transcript row that says running is not the panel.
        assert_eq!(
            background_work(&format!(
                "└ ◆ Sleep  running   3s\n{rule}\n❯\n{rule}\n{footer}\n"
            )),
            None
        );
    }
}
