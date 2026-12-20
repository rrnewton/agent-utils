//! Deterministic tick evaluation over injected gate and file-age boundaries.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::io;
use std::thread;

use indexmap::IndexMap;

use crate::cadence::{
    is_due, unresolved_render_state_keys, UNRESOLVED_RENDER_COUNT_SUFFIX,
    UNRESOLVED_RENDER_FIRST_SUFFIX, UNRESOLVED_RENDER_STATE_PREFIX,
};
use crate::emit::{
    format_action, format_clean, format_error, format_health, format_no_result, format_note,
    format_schedule, format_skipped, format_suppressed, format_tick_header, format_unevaluable,
    is_valid_protocol_record, HEALTH_STATUS_MISSING, HEALTH_STATUS_OK, HEALTH_STATUS_STALE,
};
use crate::model::{Emit, EmitKind, Gate, GateWhen, HealthCheck, Reminder, TickConfig};
use crate::protocols::{FileAgeProbe, GateRunner};
use crate::state::{flag_truthy, state_lines, OpsState};
use crate::text::{collapse_whitespace, split_lines, string_repr, trim};

const MAX_PARALLEL_GATES: usize = 8;

/// Everything produced by one tick.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TickResult {
    /// Ordered line protocol output.
    pub lines: Vec<String>,
    /// Advanced fired-state map.
    pub fired: BTreeMap<String, i64>,
    /// Number of `ACTION:` instructions emitted.
    pub actions_emitted: usize,
}

/// A rendered action or note still contains one or more template placeholders.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnresolvedPlaceholderError {
    /// Sorted unique placeholders, including their braces.
    pub placeholders: Vec<String>,
}

impl fmt::Display for UnresolvedPlaceholderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "refusing emission with unresolved placeholder(s): {}",
            self.placeholders.join(", ")
        )
    }
}

impl Error for UnresolvedPlaceholderError {}

fn kv_record(raw_line: &str) -> Option<(String, String)> {
    let line = trim(raw_line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (raw_key, raw_value) = line.split_once('=')?;
    let key = trim(raw_key);
    (!key.is_empty()).then(|| (key.to_string(), trim(raw_value).to_string()))
}

/// Parse non-comment `key=value` lines, retaining insertion order.
pub fn parse_kv_lines(text: &str) -> IndexMap<String, String> {
    split_lines(text).filter_map(kv_record).collect()
}

/// Complete newline-terminated records only, duplicates in order (#2938 tick-hub-timeout-partial-evidence).
///
/// A trailing segment with no newline may have been cut off mid-write, so
/// it is refused even when it spells `key=value`. The runner already
/// truncates there; repeating the rule here keeps fakes and other runners
/// to the same contract.
///
/// Completeness is the last `\n` alone (#2942 tick-hub-partial-line-model):
/// a bare carriage return or U+2028 after it completes nothing. The
/// complete prefix is then split with `split_lines`, the same line model
/// as `parse_kv_lines`, so another separator is a line boundary here too
/// and never survives inside a record for a downstream line reader to
/// split on.
fn complete_records(text: &str) -> Vec<(String, String)> {
    let Some(end) = text.rfind('\n') else {
        return Vec::new();
    };
    split_lines(&text[..=end]).filter_map(kv_record).collect()
}

/// Evaluate one freshness check.
pub fn evaluate_health(hc: &HealthCheck, probe: &dyn FileAgeProbe, now: i64) -> String {
    let age = probe.newest_age_secs(&hc.glob, now);
    let status = match age {
        None => HEALTH_STATUS_MISSING,
        Some(age) if age <= hc.threshold_secs => HEALTH_STATUS_OK,
        Some(_) => HEALTH_STATUS_STALE,
    };
    format_health(&hc.name, status, age, hc.threshold_secs, &hc.detail)
}

/// Exit code reserved for "I could not determine my condition".
///
/// 75 is EX_TEMPFAIL ("temporary failure, user is invited to retry"), chosen on
/// collision evidence rather than taste: across the scripts behind the live
/// gate set the codes already in use are 0, 1, 2, 3, 124 and 127. 2 is the
/// tempting choice because one gate already prints NO_RESULT while exiting 2 --
/// and it is WRONG, because argparse exits 2 on a usage error, so reserving it
/// would render a crashed gate as a non-answer. Softening a real failure into
/// NO_RESULT is the opposite of the point.
pub const NO_RESULT_EXIT: i32 = 75;

/// The first consecutive unresolved-render count that adds a distinct escalation action.
pub const REPEATED_RENDER_FAILURE_THRESHOLD: i64 = 3;

/// What one gate execution concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutcome {
    /// The gate determined its condition and it does not warrant emission.
    Quiet,
    /// The gate determined its condition and it warrants emission.
    Fire,
    /// The gate ran but could not determine its condition.
    NoResult,
}

struct ReminderEvaluation<'a> {
    reminder: &'a Reminder,
    outcome: GateOutcome,
    captured: IndexMap<String, String>,
    error: Option<String>,
    partial_records: Vec<(String, String)>,
    relayed: Vec<String>,
    relay_invalid: Vec<String>,
}

/// One gate execution: a verdict, or an error with any complete records it
/// published first. Partial records are evidence, never a verdict.
struct GateEvaluation {
    outcome: GateOutcome,
    captured: IndexMap<String, String>,
    error: Option<String>,
    partial_records: Vec<(String, String)>,
    relayed: Vec<String>,
    relay_invalid: Vec<String>,
}

/// A flag-suppressed reminder's records in a pending report: its header, then `SUPPRESSED:`.
type SuppressedLines = [String; 2];

enum PlannedReminder<'a> {
    Runnable(&'a Reminder),
    Suppressed(SuppressedLines),
}

enum ReminderReport<'a> {
    Evaluated(ReminderEvaluation<'a>),
    Suppressed(SuppressedLines),
    /// A due reminder that did not run: its header, then `SKIPPED:`. Carries no
    /// cadence stamp, so the reminder is offered again next tick.
    Skipped(SuppressedLines),
}

type EmitLine<'a> = Option<&'a mut dyn FnMut(&str) -> io::Result<()>>;

fn gate_fires(when: GateWhen, returncode: i32, stdout: &str) -> bool {
    match when {
        GateWhen::Success => returncode == 0,
        GateWhen::Failure => returncode != 0,
        GateWhen::Nonempty => !trim(stdout).is_empty(),
        GateWhen::Always => true,
    }
}

fn eval_gate(gate: Option<&Gate>, runner: &dyn GateRunner) -> GateEvaluation {
    let Some(gate) = gate else {
        return GateEvaluation {
            outcome: GateOutcome::Fire,
            captured: IndexMap::new(),
            error: None,
            partial_records: Vec::new(),
            relayed: Vec::new(),
            relay_invalid: Vec::new(),
        };
    };
    let result = runner.run(
        &gate.cmd,
        gate.timeout_secs.and_then(|secs| u64::try_from(secs).ok()),
    );
    interpret_gate_result(gate, result)
}

fn parse_relay_stdout(stdout: &str) -> (Vec<String>, Vec<String>) {
    let mut relayed = Vec::new();
    let mut invalid = Vec::new();
    for raw_line in split_lines(stdout) {
        if trim(raw_line).is_empty() {
            continue;
        }
        if is_valid_protocol_record(raw_line) {
            relayed.push(raw_line.to_string());
        } else {
            invalid.push(collapse_whitespace(raw_line));
        }
    }
    (relayed, invalid)
}

fn interpret_gate_result(gate: &Gate, result: crate::protocols::GateResult) -> GateEvaluation {
    if !result.ok {
        return GateEvaluation {
            outcome: GateOutcome::Quiet,
            captured: IndexMap::new(),
            error: Some(format!(
                "gate command could not run ({}): {}",
                string_repr(&gate.cmd),
                result.error.as_deref().unwrap_or("None")
            )),
            partial_records: if gate.capture {
                complete_records(&result.stdout)
            } else {
                Vec::new()
            },
            relayed: Vec::new(),
            relay_invalid: Vec::new(),
        };
    }
    // Checked BEFORE `when`, so a gate that cannot determine its condition is
    // never reinterpreted through a fire/quiet rule. Under `when: failure` a
    // 75 would otherwise read as an ordinary failure verdict; under
    // `when: success` it would read as a clean pass, which is the exact
    // silence-means-healthy collapse this exists to remove.
    if result.returncode == NO_RESULT_EXIT {
        let captured = if gate.capture || gate.relay {
            parse_kv_lines(&result.stdout)
        } else {
            IndexMap::new()
        };
        return GateEvaluation {
            outcome: GateOutcome::NoResult,
            captured,
            error: None,
            partial_records: Vec::new(),
            relayed: Vec::new(),
            relay_invalid: Vec::new(),
        };
    }
    if gate.relay {
        match gate.when {
            GateWhen::Success if result.returncode != 0 => {
                return GateEvaluation {
                    outcome: GateOutcome::Quiet,
                    captured: IndexMap::new(),
                    error: Some(format!(
                        "relay gate exited with status {} ({})",
                        result.returncode,
                        string_repr(&gate.cmd)
                    )),
                    partial_records: Vec::new(),
                    relayed: Vec::new(),
                    relay_invalid: Vec::new(),
                };
            }
            GateWhen::Failure if result.returncode == 0 => {
                return GateEvaluation {
                    outcome: GateOutcome::Quiet,
                    captured: IndexMap::new(),
                    error: None,
                    partial_records: Vec::new(),
                    relayed: Vec::new(),
                    relay_invalid: Vec::new(),
                };
            }
            _ => {}
        }
        let (relayed, mut relay_invalid) = parse_relay_stdout(&result.stdout);
        if relayed.is_empty() && relay_invalid.is_empty() {
            if gate.when == GateWhen::Failure {
                relay_invalid.push(format!(
                    "exited with status {} and produced no protocol output",
                    result.returncode
                ));
                return GateEvaluation {
                    outcome: GateOutcome::Fire,
                    captured: IndexMap::new(),
                    error: None,
                    partial_records: Vec::new(),
                    relayed,
                    relay_invalid,
                };
            }
            return GateEvaluation {
                outcome: GateOutcome::Quiet,
                captured: IndexMap::new(),
                error: None,
                partial_records: Vec::new(),
                relayed,
                relay_invalid,
            };
        }
        return GateEvaluation {
            outcome: GateOutcome::Fire,
            captured: IndexMap::new(),
            error: None,
            partial_records: Vec::new(),
            relayed,
            relay_invalid,
        };
    }
    let captured = if gate.capture {
        parse_kv_lines(&result.stdout)
    } else {
        IndexMap::new()
    };
    let outcome = if gate_fires(gate.when, result.returncode, &result.stdout) {
        GateOutcome::Fire
    } else {
        GateOutcome::Quiet
    };
    GateEvaluation {
        outcome,
        captured,
        error: None,
        partial_records: Vec::new(),
        relayed: Vec::new(),
        relay_invalid: Vec::new(),
    }
}

fn placeholder_names(placeholders: &[String]) -> String {
    placeholders
        .iter()
        .map(|placeholder| {
            placeholder
                .strip_prefix('{')
                .and_then(|value| value.strip_suffix('}'))
                .unwrap_or(placeholder)
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// One complete record from an incomplete gate (#2938 tick-hub-timeout-partial-evidence).
///
/// Static literal configured fields keep routing context; a field holding
/// braces is a template we cannot honestly fill from one record, so it is
/// omitted. The typed partial fields are written last and win collisions.
/// Key and value whitespace is collapsed as the no-signal detail is, so
/// no separator from gate stdout reaches the fields or title even if a
/// record arrives by a path other than `complete_records`.
fn partial_action(reminder: &crate::model::Reminder, key: &str, value: &str) -> String {
    let key = collapse_whitespace(key);
    let value = collapse_whitespace(value);
    let mut fields: IndexMap<String, String> = reminder
        .emit
        .fields
        .iter()
        .filter(|(_, field)| !field.contains('{') && !field.contains('}'))
        .map(|(name, field)| (name.clone(), field.clone()))
        .collect();
    fields.insert("outcome".into(), "PARTIAL".into());
    fields.insert("gate".into(), reminder.name.clone());
    fields.insert("key".into(), key.to_string());
    fields.insert("value".into(), value.to_string());
    format_action(
        if reminder.emit.skill.is_empty() {
            "tick-hub-partial"
        } else {
            &reminder.emit.skill
        },
        &fields,
        &format!(
            "PARTIAL gate={}: incomplete gate record {key}={value}",
            reminder.name
        ),
    )
}

fn no_signal_action(
    reminder: &crate::model::Reminder,
    reason: &str,
    detail: &str,
    missing_placeholders: &[String],
) -> String {
    let mut fields = IndexMap::from([
        ("component".into(), "tick-hub-reporting".into()),
        ("outcome".into(), "NO-SIGNAL".into()),
        ("gate".into(), reminder.name.clone()),
        ("reason".into(), reason.into()),
    ]);
    let detail: String = collapse_whitespace(detail).chars().take(240).collect();
    if !detail.is_empty() {
        fields.insert("detail".into(), detail);
    }
    let mut title = format!("NO-SIGNAL gate={}: {reason}", reminder.name);
    if !missing_placeholders.is_empty() {
        let missing = placeholder_names(missing_placeholders);
        fields.insert("missing_placeholders".into(), missing.clone());
        title.push_str(&format!("; missing placeholder(s)={missing}"));
    }
    format_action(
        if reminder.emit.skill.is_empty() {
            "tick-hub-no-signal"
        } else {
            &reminder.emit.skill
        },
        &fields,
        &title,
    )
}

fn repeated_render_failure_action(
    reminder: &crate::model::Reminder,
    consecutive_failures: i64,
    first_failure_epoch: i64,
    missing_placeholders: &[String],
) -> String {
    let missing = placeholder_names(missing_placeholders);
    let fields = IndexMap::from([
        ("component".into(), "tick-hub-reporting".into()),
        ("outcome".into(), "NO-SIGNAL".into()),
        ("gate".into(), reminder.name.clone()),
        ("reason".into(), "unresolved-placeholder".into()),
        (
            "consecutive_failures".into(),
            consecutive_failures.to_string(),
        ),
        (
            "first_failure_epoch".into(),
            first_failure_epoch.to_string(),
        ),
        ("missing_placeholders".into(), missing.clone()),
    ]);
    let title = format!(
        "NO-SIGNAL gate={}: unresolved-placeholder repeated for {consecutive_failures} consecutive render failures since first_failure_epoch={first_failure_epoch}; missing placeholder(s)={missing}",
        reminder.name
    );
    format_action(
        if reminder.emit.skill.is_empty() {
            "tick-hub-no-signal"
        } else {
            &reminder.emit.skill
        },
        &fields,
        &title,
    )
}

/// Placeholder spans in one template: (start, end inclusive, name).
fn placeholder_spans(text: &str) -> Vec<(usize, usize, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'{' || (index > 0 && bytes[index - 1] == b'{') {
            index += 1;
            continue;
        }
        let first = index + 1;
        if first >= bytes.len() || !(bytes[first].is_ascii_alphabetic() || bytes[first] == b'_') {
            index += 1;
            continue;
        }
        let mut end = first + 1;
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'.' | b'-'))
        {
            end += 1;
        }
        if end < bytes.len()
            && bytes[end] == b'}'
            && (end + 1 == bytes.len() || bytes[end + 1] != b'}')
        {
            found.push((index, end, text[first..end].to_string()));
            index = end + 1;
        } else {
            index += 1;
        }
    }
    found
}

/// Expand placeholders in one template, in one pass (#2937). Only `text` is
/// scanned: a captured value is a leaf, copied byte for byte even if it
/// spells a placeholder; a configured field is itself a template, with a
/// cycle left unresolved; an unknown name is recorded in `unresolved`.
fn render_template(
    text: &str,
    fields: &IndexMap<String, String>,
    captured: &IndexMap<String, String>,
    unresolved: &mut BTreeSet<String>,
    stack: &[String],
) -> String {
    let mut out = String::new();
    let mut last = 0;
    for (start, end, key) in placeholder_spans(text) {
        out.push_str(&text[last..start]);
        if let Some(value) = captured.get(&key) {
            out.push_str(value);
        } else if let Some(value) = fields.get(&key).filter(|_| !stack.contains(&key)) {
            let mut next = stack.to_vec();
            next.push(key);
            out.push_str(&render_template(value, fields, captured, unresolved, &next));
        } else {
            unresolved.insert(text[start..=end].to_string());
            out.push_str(&text[start..=end]);
        }
        last = end + 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Render a fired emission, including captured-field interpolation.
/// Captured values are literal data, never templates (#2937).
pub fn render_emit(
    emit: &Emit,
    captured: &IndexMap<String, String>,
) -> Result<String, UnresolvedPlaceholderError> {
    let mut unresolved = BTreeSet::new();
    let mut merged = IndexMap::new();
    for (key, value) in &emit.fields {
        let rendered = match captured.get(key) {
            Some(captured_value) => captured_value.clone(),
            None => render_template(
                value,
                &emit.fields,
                captured,
                &mut unresolved,
                std::slice::from_ref(key),
            ),
        };
        merged.insert(key.clone(), rendered);
    }
    for (key, value) in captured {
        merged.entry(key.clone()).or_insert_with(|| value.clone());
    }
    let title = render_template(&emit.title, &emit.fields, captured, &mut unresolved, &[]);
    if !unresolved.is_empty() {
        return Err(UnresolvedPlaceholderError {
            placeholders: unresolved.into_iter().collect(),
        });
    }
    Ok(match emit.kind {
        EmitKind::Note => format_note(&title),
        EmitKind::Action => format_action(&emit.skill, &merged, &title),
    })
}

fn clear_render_failure_state(state: &mut BTreeMap<String, i64>, reminder_name: &str) {
    let (count_key, first_key) = unresolved_render_state_keys(reminder_name);
    state.remove(&count_key);
    state.remove(&first_key);
}

fn record_render_failure(
    state: &mut BTreeMap<String, i64>,
    reminder_name: &str,
    now: i64,
) -> (i64, i64) {
    let (count_key, first_key) = unresolved_render_state_keys(reminder_name);
    let previous_count = state.get(&count_key).copied().unwrap_or(0).max(0);
    let consecutive = previous_count.saturating_add(1);
    let first_failure_epoch = if previous_count == 0 {
        now.max(0)
    } else {
        state.get(&first_key).copied().unwrap_or(now.max(0)).max(0)
    };
    state.insert(count_key, consecutive);
    state.insert(first_key, first_failure_epoch);
    (consecutive, first_failure_epoch)
}

fn prune_removed_render_failure_state(
    state: &mut BTreeMap<String, i64>,
    reminder_names: &BTreeSet<&str>,
) {
    state.retain(|key, _| {
        let Some(rest) = key.strip_prefix(UNRESOLVED_RENDER_STATE_PREFIX) else {
            return true;
        };
        let name = rest
            .strip_suffix(UNRESOLVED_RENDER_COUNT_SUFFIX)
            .or_else(|| rest.strip_suffix(UNRESOLVED_RENDER_FIRST_SUFFIX));
        name.is_some_and(|name| !name.is_empty() && reminder_names.contains(name))
    });
}

/// Topologically order runnable indices by `after` edges (stable).
///
/// Only edges between two runnable reminders in this tick's set constrain
/// order; an edge naming a reminder absent this tick is vacuous. Ties keep
/// config order, so a config without `after` edges yields config order
/// exactly. A cycle (refused at load; reachable only by direct construction)
/// falls back to config order for the remaining reminders rather than hanging.
fn execution_order(planned: &[PlannedReminder<'_>]) -> Vec<usize> {
    let mut index_of = BTreeMap::new();
    for (index, entry) in planned.iter().enumerate() {
        if let PlannedReminder::Runnable(reminder) = entry {
            index_of.insert(reminder.name.clone(), index);
        }
    }
    let mut placed: Vec<usize> = Vec::new();
    let mut placed_set = BTreeSet::new();
    let mut remaining: BTreeSet<usize> = index_of.values().copied().collect();
    while !remaining.is_empty() {
        let mut chosen = None;
        for &index in &remaining {
            let PlannedReminder::Runnable(reminder) = &planned[index] else {
                continue;
            };
            if reminder
                .after
                .iter()
                .filter(|edge| index_of.contains_key(&edge.name))
                .all(|edge| placed_set.contains(&index_of[&edge.name]))
            {
                chosen = Some(index);
                break;
            }
        }
        let Some(index) = chosen else {
            placed.extend(remaining.iter().copied());
            break;
        };
        placed.push(index);
        placed_set.insert(index);
        remaining.remove(&index);
    }
    placed
}

fn succeeded(evaluation: &ReminderEvaluation<'_>) -> bool {
    evaluation.error.is_none()
        && evaluation.relay_invalid.is_empty()
        && matches!(evaluation.outcome, GateOutcome::Fire | GateOutcome::Quiet)
}

fn record_line(lines: &mut Vec<String>, emit: &mut EmitLine<'_>, line: String) -> io::Result<()> {
    lines.push(line);
    if let Some(callback) = emit.as_deref_mut() {
        callback(lines.last().expect("line was just appended"))?;
    }
    Ok(())
}

/// The header that opens a reminder's records: `[tick-hub: NAME · SCHEDULE]`.
fn reminder_header(reminder: &crate::model::Reminder) -> String {
    format_tick_header(
        &reminder.name,
        &format_schedule(reminder.cadence_secs, reminder.cadence_offset_secs),
    )
}

/// The header that opens the ops-state action, which no reminder owns and every tick checks.
fn ops_state_header() -> String {
    format_tick_header("ops-state", "every tick")
}

/// Plan one tick's reminders in config order: the single due computation
/// shared by [`run_tick`] and [`plan_due`], so the two cannot drift.
///
/// A disabled ops-state plans nothing. A due reminder whose
/// `requires_flags` are not all truthy is not runnable: it is held as
/// suppressed only when `report_pending` asks for that record, and omitted
/// otherwise. Cadence itself, including phased offsets and windows, is
/// [`is_due`]'s alone.
fn planned_reminders<'a>(
    config: &'a TickConfig,
    state: &OpsState,
    now: i64,
    fired: &BTreeMap<String, i64>,
    report_pending: bool,
) -> Vec<PlannedReminder<'a>> {
    if !state.enabled {
        return Vec::new();
    }
    let mut planned = Vec::new();
    for reminder in &config.reminders {
        if !is_due(
            &reminder.name,
            reminder.cadence_secs,
            now,
            fired,
            reminder.cadence_offset_secs,
            reminder.cadence_window_secs,
        ) {
            continue;
        }
        if !reminder
            .requires_flags
            .iter()
            .all(|name| flag_truthy(&state.flags, name))
        {
            if report_pending {
                let missing = reminder
                    .requires_flags
                    .iter()
                    .filter(|name| !flag_truthy(&state.flags, name))
                    .cloned()
                    .collect::<Vec<_>>();
                planned.push(PlannedReminder::Suppressed([
                    reminder_header(reminder),
                    format_suppressed(&reminder.name, &missing),
                ]));
            }
            continue;
        }
        planned.push(PlannedReminder::Runnable(reminder));
    }
    planned
}

/// List the headers of every reminder due and runnable at `now`, one per
/// reminder in config order: the dry-run plan for a tick.
///
/// This is all-due listing, not a tick. It takes no gate runner and no
/// file-age probe, so it cannot run a gate or a health check, and it
/// borrows `fired` shared, so it writes no fired state. The headers are
/// exactly the `[tick-hub: NAME · SCHEDULE]` lines a tick opens those
/// reminders' records with, and nothing else is listed: no health, state,
/// `CLEAN:`/`SUPPRESSED:`, or summary lines.
///
/// The signature carries `state` and `fired` beside `config` because the
/// config alone cannot answer dueness: it holds no last-fired epochs, no
/// master switch, and no flags. Those are the same inputs [`run_tick`]
/// plans from, and planning reuses its computation rather than restating
/// it. In particular an empty `fired` map means no reminder has ever
/// fired, so every cadence — phased ones included — is due, subject to
/// the two rules below.
///
/// A disabled ops-state yields no headers, as a tick runs no reminders
/// then. A due reminder whose `requires_flags` are missing or untruthy
/// is not runnable and is excluded, with no suppressed record.
///
/// Due and runnable is a planning verdict, not a prediction of the tick:
/// a gate may still be quiet or fail, and the execution-time deadline
/// and `after`-edge skips are not applied here, so a listed reminder can
/// still emit `SKIPPED:` (or nothing) when the tick actually runs.
/// Config order is likewise the planning order, not the `after`-edge
/// execution order.
pub fn plan_due(
    config: &TickConfig,
    state: &OpsState,
    now: i64,
    fired: &BTreeMap<String, i64>,
) -> Vec<String> {
    planned_reminders(config, state, now, fired, false)
        .into_iter()
        .filter_map(|entry| match entry {
            PlannedReminder::Runnable(reminder) => Some(reminder_header(reminder)),
            PlannedReminder::Suppressed(_) => None,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn render_evaluation(
    evaluation: &ReminderEvaluation<'_>,
    unavailable: &BTreeSet<String>,
    new_fired: &mut BTreeMap<String, i64>,
    now: i64,
    lines: &mut Vec<String>,
    emit: &mut EmitLine<'_>,
    report_pending: bool,
) -> io::Result<usize> {
    let reminder = evaluation.reminder;
    // Every group of records a reminder writes opens with its header (#609
    // sender-header-mandatory), so each one forwarded to an agent says where it came from.
    if let Some(error) = &evaluation.error {
        clear_render_failure_state(new_fired, &reminder.name);
        record_line(lines, emit, reminder_header(reminder))?;
        // Complete records published first, as partial actions; they do
        // not soften the coverage verdict. The ERROR and counted
        // NO-SIGNAL follow, and cadence stays unconsumed.
        for (key, value) in &evaluation.partial_records {
            record_line(lines, emit, partial_action(reminder, key, value))?;
        }
        record_line(
            lines,
            emit,
            format_error(&format!("reminder {}: {error}", reminder.name)),
        )?;
        record_line(
            lines,
            emit,
            no_signal_action(reminder, "gate-execution-error", error, &[]),
        )?;
        return Ok(1 + evaluation.partial_records.len());
    }
    if evaluation.outcome == GateOutcome::NoResult {
        clear_render_failure_state(new_fired, &reminder.name);
        let detail = evaluation
            .captured
            .get("summary")
            .map(String::as_str)
            .unwrap_or("");
        record_line(lines, emit, reminder_header(reminder))?;
        record_line(lines, emit, format_no_result(&reminder.name, detail))?;
        record_line(
            lines,
            emit,
            no_signal_action(reminder, "could-not-determine", detail, &[]),
        )?;
        return Ok(1);
    }
    if evaluation.outcome == GateOutcome::Quiet {
        clear_render_failure_state(new_fired, &reminder.name);
        let unavailable_dependencies: Vec<String> = reminder
            .depends_on
            .iter()
            .filter(|dependency| unavailable.contains(*dependency))
            .cloned()
            .collect();
        if !unavailable_dependencies.is_empty() {
            record_line(lines, emit, reminder_header(reminder))?;
            record_line(
                lines,
                emit,
                format_unevaluable(&reminder.name, &unavailable_dependencies),
            )?;
            record_line(
                lines,
                emit,
                no_signal_action(
                    reminder,
                    "dependency-could-not-determine",
                    &unavailable_dependencies.join(","),
                    &[],
                ),
            )?;
            return Ok(1);
        }
        if report_pending {
            record_line(lines, emit, reminder_header(reminder))?;
            record_line(lines, emit, format_clean(&reminder.name))?;
        }
        new_fired.insert(reminder.name.clone(), now);
        return Ok(0);
    }
    record_line(lines, emit, reminder_header(reminder))?;
    if reminder.gate.as_ref().is_some_and(|gate| gate.relay) {
        clear_render_failure_state(new_fired, &reminder.name);
        let mut actions = 0;
        for line in &evaluation.relayed {
            if line.starts_with("ACTION: ") {
                actions += 1;
            }
            record_line(lines, emit, line.clone())?;
        }
        if !evaluation.relay_invalid.is_empty() {
            let first: String = evaluation.relay_invalid[0].chars().take(240).collect();
            let message = if evaluation.relay_invalid.len() == 1 {
                format!(
                    "reminder {}: relay gate emitted non-protocol output: {first}",
                    reminder.name
                )
            } else {
                format!(
                    "reminder {}: relay gate emitted {} non-protocol lines (first: {first})",
                    reminder.name,
                    evaluation.relay_invalid.len()
                )
            };
            record_line(lines, emit, format_error(&message))?;
            return Ok(actions);
        }
        new_fired.insert(reminder.name.clone(), now);
        return Ok(actions);
    }
    let line = match render_emit(&reminder.emit, &evaluation.captured) {
        Ok(line) => line,
        Err(error) => {
            record_line(
                lines,
                emit,
                format_error(&format!("reminder {}: {error}", reminder.name)),
            )?;
            record_line(
                lines,
                emit,
                no_signal_action(reminder, "unresolved-placeholder", "", &error.placeholders),
            )?;
            let mut actions = 1;
            let (consecutive, first_failure_epoch) =
                record_render_failure(new_fired, &reminder.name, now);
            if consecutive >= REPEATED_RENDER_FAILURE_THRESHOLD {
                record_line(
                    lines,
                    emit,
                    repeated_render_failure_action(
                        reminder,
                        consecutive,
                        first_failure_epoch,
                        &error.placeholders,
                    ),
                )?;
                actions += 1;
            }
            return Ok(actions);
        }
    };
    clear_render_failure_state(new_fired, &reminder.name);
    new_fired.insert(reminder.name.clone(), now);
    let actions = usize::from(line.starts_with("ACTION: "));
    record_line(lines, emit, line)?;
    Ok(actions)
}

#[allow(clippy::too_many_arguments)]
fn render_after_dependency_pass(
    reports: &[ReminderReport<'_>],
    render_from: usize,
    new_fired: &mut BTreeMap<String, i64>,
    now: i64,
    lines: &mut Vec<String>,
    emit: &mut EmitLine<'_>,
    report_pending: bool,
) -> io::Result<usize> {
    // An execution error is unavailable too: partial evidence is not a
    // verdict, so a quiet dependent must not read clean off it.
    let mut unavailable: BTreeSet<String> = reports
        .iter()
        .filter_map(|report| match report {
            ReminderReport::Evaluated(evaluation)
                if evaluation.error.is_some()
                    || evaluation.outcome == GateOutcome::NoResult
                    || !evaluation.relay_invalid.is_empty() =>
            {
                Some(evaluation.reminder.name.clone())
            }
            _ => None,
        })
        .collect();
    loop {
        let mut changed = false;
        for report in reports {
            let ReminderReport::Evaluated(evaluation) = report else {
                continue;
            };
            if evaluation.error.is_some()
                || evaluation.outcome != GateOutcome::Quiet
                || unavailable.contains(&evaluation.reminder.name)
            {
                continue;
            }
            if evaluation
                .reminder
                .depends_on
                .iter()
                .any(|dependency| unavailable.contains(dependency))
            {
                unavailable.insert(evaluation.reminder.name.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut actions = 0;
    for report in &reports[render_from..] {
        match report {
            ReminderReport::Suppressed(suppressed) | ReminderReport::Skipped(suppressed) => {
                for line in suppressed {
                    record_line(lines, emit, line.clone())?;
                }
            }
            ReminderReport::Evaluated(evaluation) => {
                actions += render_evaluation(
                    evaluation,
                    &unavailable,
                    new_fired,
                    now,
                    lines,
                    emit,
                    report_pending,
                )?;
            }
        }
    }
    Ok(actions)
}

/// Run one tick using explicit time and injected side-effect boundaries.
#[allow(clippy::too_many_arguments)]
pub fn run_tick(
    config: &TickConfig,
    state: &OpsState,
    now: i64,
    fired: &BTreeMap<String, i64>,
    gate_runner: &dyn GateRunner,
    age_probe: &dyn FileAgeProbe,
    current_tick_min: Option<i64>,
) -> TickResult {
    run_tick_inner(
        config,
        state,
        now,
        fired,
        gate_runner,
        age_probe,
        current_tick_min,
        false,
        None,
    )
    .expect("a tick without an emission callback cannot fail to write")
}

/// Run one tick while reporting each final line as soon as config order permits.
#[allow(clippy::too_many_arguments)]
pub fn run_tick_with_emit(
    config: &TickConfig,
    state: &OpsState,
    now: i64,
    fired: &BTreeMap<String, i64>,
    gate_runner: &dyn GateRunner,
    age_probe: &dyn FileAgeProbe,
    current_tick_min: Option<i64>,
    report_pending: bool,
    emit: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<TickResult> {
    run_tick_inner(
        config,
        state,
        now,
        fired,
        gate_runner,
        age_probe,
        current_tick_min,
        report_pending,
        Some(emit),
    )
}

#[allow(clippy::too_many_arguments)]
fn run_tick_inner(
    config: &TickConfig,
    state: &OpsState,
    now: i64,
    fired: &BTreeMap<String, i64>,
    gate_runner: &dyn GateRunner,
    age_probe: &dyn FileAgeProbe,
    current_tick_min: Option<i64>,
    report_pending: bool,
    mut emit: EmitLine<'_>,
) -> io::Result<TickResult> {
    let mut lines = Vec::new();
    let mut actions = 0;
    for health in &config.health_checks {
        record_line(
            &mut lines,
            &mut emit,
            evaluate_health(health, age_probe, now),
        )?;
    }
    for line in state_lines(state, current_tick_min) {
        if line.starts_with("ACTION: ") {
            actions += 1;
            record_line(&mut lines, &mut emit, ops_state_header())?;
        }
        record_line(&mut lines, &mut emit, line)?;
    }
    let mut new_fired = fired.clone();
    let reminder_names = config
        .reminders
        .iter()
        .map(|reminder| reminder.name.as_str())
        .collect::<BTreeSet<_>>();
    prune_removed_render_failure_state(&mut new_fired, &reminder_names);
    if state.enabled {
        let planned = planned_reminders(config, state, now, fired, report_pending);

        // Deadline and after-edge configs evaluate serially in execution
        // (topological) order and render afterwards: a gate may only start
        // once its prerequisites and the remaining budget are known, so no
        // prefix verdict is final early. Configs using neither feature keep
        // the streaming path below exactly.
        let ordered_mode = config.deadline_secs.is_some()
            || planned.iter().any(|entry| {
                matches!(entry, PlannedReminder::Runnable(reminder) if !reminder.after.is_empty())
            });
        let stream_prefix_len = if emit.is_some() && !ordered_mode {
            planned
                .iter()
                .position(|entry| {
                    matches!(entry, PlannedReminder::Runnable(reminder) if !reminder.depends_on.is_empty())
                })
                .unwrap_or(planned.len())
        } else {
            0
        };
        let no_dependencies = BTreeSet::new();
        let mut reports = Vec::new();
        let mut precomputed: BTreeMap<usize, ReminderReport<'_>> = BTreeMap::new();
        if ordered_mode {
            let planned_names: BTreeSet<&str> = planned
                .iter()
                .filter_map(|entry| match entry {
                    PlannedReminder::Runnable(reminder) => Some(reminder.name.as_str()),
                    _ => None,
                })
                .collect();
            let mut succeeded_by_name: BTreeMap<String, bool> = BTreeMap::new();
            let mut skipped_names: BTreeSet<String> = BTreeSet::new();
            let mut remaining_budget = config.deadline_secs;
            for index in execution_order(&planned) {
                let PlannedReminder::Runnable(reminder) = &planned[index] else {
                    continue;
                };
                let reminder = *reminder;
                let skipped_prereqs: Vec<&str> = reminder
                    .after
                    .iter()
                    .filter(|edge| skipped_names.contains(&edge.name))
                    .map(|edge| edge.name.as_str())
                    .collect();
                if !skipped_prereqs.is_empty() {
                    precomputed.insert(
                        index,
                        ReminderReport::Skipped([
                            reminder_header(reminder),
                            format_skipped(
                                &reminder.name,
                                &format!("prerequisite {} was skipped", skipped_prereqs.join(",")),
                            ),
                        ]),
                    );
                    skipped_names.insert(reminder.name.clone());
                    continue;
                }
                let failed_prereqs: Vec<&str> = reminder
                    .after
                    .iter()
                    .filter(|edge| {
                        edge.require_success
                            && planned_names.contains(edge.name.as_str())
                            && succeeded_by_name.get(&edge.name).is_some_and(|ok| !ok)
                    })
                    .map(|edge| edge.name.as_str())
                    .collect();
                if !failed_prereqs.is_empty() {
                    precomputed.insert(
                        index,
                        ReminderReport::Skipped([
                            reminder_header(reminder),
                            format_skipped(
                                &reminder.name,
                                &format!(
                                    "prerequisite {} did not succeed",
                                    failed_prereqs.join(",")
                                ),
                            ),
                        ]),
                    );
                    skipped_names.insert(reminder.name.clone());
                    continue;
                }
                let bound = reminder.max_duration_secs.unwrap_or(0);
                if let Some(remaining) = remaining_budget {
                    if bound > remaining {
                        precomputed.insert(
                            index,
                            ReminderReport::Skipped([
                                reminder_header(reminder),
                                format_skipped(
                                    &reminder.name,
                                    &format!(
                                        "declared bound {bound}s exceeds remaining tick budget {remaining}s (tick deadline {}s)",
                                        config.deadline_secs.unwrap_or(0)
                                    ),
                                ),
                            ]),
                        );
                        skipped_names.insert(reminder.name.clone());
                        continue;
                    }
                    remaining_budget = Some(remaining - bound);
                }
                let evaluated = eval_gate(reminder.gate.as_ref(), gate_runner);
                let evaluation = ReminderEvaluation {
                    reminder,
                    outcome: evaluated.outcome,
                    captured: evaluated.captured,
                    error: evaluated.error,
                    partial_records: evaluated.partial_records,
                    relayed: evaluated.relayed,
                    relay_invalid: evaluated.relay_invalid,
                };
                succeeded_by_name.insert(reminder.name.clone(), succeeded(&evaluation));
                precomputed.insert(index, ReminderReport::Evaluated(evaluation));
            }
        }
        let parallel_indexes = if ordered_mode {
            Vec::new()
        } else {
            planned
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| match entry {
                    PlannedReminder::Runnable(reminder)
                        if reminder.gate.as_ref().is_some_and(|gate| gate.parallel) =>
                    {
                        Some(index)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        thread::scope(|scope| -> io::Result<()> {
            let mut parallel = BTreeMap::new();
            if parallel_indexes.len() >= 2 {
                for index in parallel_indexes.iter().take(MAX_PARALLEL_GATES) {
                    let PlannedReminder::Runnable(reminder) = &planned[*index] else {
                        unreachable!("parallel indexes contain runnable reminders")
                    };
                    let reminder = *reminder;
                    parallel.insert(
                        *index,
                        scope.spawn(move || eval_gate(reminder.gate.as_ref(), gate_runner)),
                    );
                }
            }
            let mut next_parallel = MAX_PARALLEL_GATES;
            for (index, entry) in planned.iter().enumerate() {
                let report = if let Some(report) = precomputed.remove(&index) {
                    report
                } else {
                    match entry {
                        PlannedReminder::Suppressed(lines) => {
                            ReminderReport::Suppressed(lines.clone())
                        }
                        PlannedReminder::Runnable(reminder) => {
                            let evaluated = match parallel.remove(&index) {
                                Some(handle) => {
                                    let result = handle.join().unwrap_or_else(|_| GateEvaluation {
                                        outcome: GateOutcome::Quiet,
                                        captured: IndexMap::new(),
                                        error: Some("parallel gate worker panicked".into()),
                                        partial_records: Vec::new(),
                                        relayed: Vec::new(),
                                        relay_invalid: Vec::new(),
                                    });
                                    if let Some(next_index) = parallel_indexes.get(next_parallel) {
                                        let PlannedReminder::Runnable(next_reminder) =
                                            &planned[*next_index]
                                        else {
                                            unreachable!(
                                                "parallel indexes contain runnable reminders"
                                            )
                                        };
                                        let next_reminder = *next_reminder;
                                        parallel.insert(
                                            *next_index,
                                            scope.spawn(move || {
                                                eval_gate(next_reminder.gate.as_ref(), gate_runner)
                                            }),
                                        );
                                        next_parallel += 1;
                                    }
                                    result
                                }
                                None => eval_gate(reminder.gate.as_ref(), gate_runner),
                            };
                            ReminderReport::Evaluated(ReminderEvaluation {
                                reminder,
                                outcome: evaluated.outcome,
                                captured: evaluated.captured,
                                error: evaluated.error,
                                partial_records: evaluated.partial_records,
                                relayed: evaluated.relayed,
                                relay_invalid: evaluated.relay_invalid,
                            })
                        }
                    }
                };
                reports.push(report);
                if index < stream_prefix_len {
                    match reports.last().expect("report was just appended") {
                        ReminderReport::Suppressed(suppressed)
                        | ReminderReport::Skipped(suppressed) => {
                            for line in suppressed {
                                record_line(&mut lines, &mut emit, line.clone())?;
                            }
                        }
                        ReminderReport::Evaluated(evaluation) => {
                            actions += render_evaluation(
                                evaluation,
                                &no_dependencies,
                                &mut new_fired,
                                now,
                                &mut lines,
                                &mut emit,
                                report_pending,
                            )?;
                        }
                    }
                }
            }
            Ok(())
        })?;
        if stream_prefix_len < reports.len() {
            actions += render_after_dependency_pass(
                &reports,
                stream_prefix_len,
                &mut new_fired,
                now,
                &mut lines,
                &mut emit,
                report_pending,
            )?;
        }
    }
    record_line(
        &mut lines,
        &mut emit,
        format_note(&format!("emitted {actions} instruction(s) this tick")),
    )?;
    Ok(TickResult {
        lines,
        fired: new_fired,
        actions_emitted: actions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AfterEdge, Emit, Gate, HealthCheck, Reminder};
    use crate::protocols::GateResult;
    use crate::state::FlagValue;
    use std::sync::{Arc, Mutex};

    struct FakeGate {
        outcomes: BTreeMap<String, GateResult>,
        calls: Mutex<Vec<String>>,
    }

    impl GateRunner for FakeGate {
        fn run(&self, cmd: &str, _timeout_secs: Option<u64>) -> GateResult {
            self.calls.lock().unwrap().push(cmd.to_string());
            self.outcomes
                .get(cmd)
                .cloned()
                .unwrap_or_else(|| GateResult::completed(0, ""))
        }
    }

    struct FakeProbe(BTreeMap<String, Option<i64>>);

    impl FileAgeProbe for FakeProbe {
        fn newest_age_secs(&self, pattern: &str, _now: i64) -> Option<i64> {
            self.0.get(pattern).copied().flatten()
        }
    }

    fn fakes() -> (FakeGate, FakeProbe) {
        (
            FakeGate {
                outcomes: BTreeMap::new(),
                calls: Mutex::new(Vec::new()),
            },
            FakeProbe(BTreeMap::new()),
        )
    }

    #[test]
    fn health_and_trailing_summary_are_ordered() {
        let config = TickConfig {
            health_checks: vec![
                HealthCheck {
                    name: "fresh".into(),
                    glob: "/f".into(),
                    threshold_secs: 100,
                    detail: "f".into(),
                },
                HealthCheck {
                    name: "gone".into(),
                    glob: "/g".into(),
                    threshold_secs: 100,
                    detail: "g".into(),
                },
            ],
            ..TickConfig::default()
        };
        let (gate, _) = fakes();
        let probe = FakeProbe(BTreeMap::from([
            ("/f".into(), Some(10)),
            ("/g".into(), None),
        ]));
        let result = run_tick(
            &config,
            &OpsState::default(),
            0,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(result.lines[0].starts_with("HEALTH: fresh ok"));
        assert!(result.lines[1].starts_with("HEALTH: gone missing"));
        assert_eq!(
            result.lines.last().unwrap(),
            "NOTE: emitted 0 instruction(s) this tick"
        );
    }

    #[test]
    fn explicitly_parallel_gates_overlap_and_keep_config_order() {
        let marker = std::env::temp_dir().join(format!(
            "tick-hub-parallel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut first = Reminder::new("first", Emit::action("warn", "first"));
        let mut first_gate = Gate::new(format!(
            "for unused in $(seq 1 200); do [ -e {} ] && exit 1; sleep 0.01; done; exit 75",
            marker.display()
        ));
        first_gate.when = GateWhen::Failure;
        first_gate.parallel = true;
        first.gate = Some(first_gate);

        let mut second = Reminder::new("second", Emit::action("warn", "second"));
        let mut second_gate = Gate::new(format!("sleep 0.1; : > {}; exit 1", marker.display()));
        second_gate.when = GateWhen::Failure;
        second_gate.parallel = true;
        second.gate = Some(second_gate);

        let result = run_tick(
            &TickConfig {
                reminders: vec![first, second],
                ..TickConfig::default()
            },
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &crate::probes::SubprocessGateRunner::new(4),
            &FakeProbe(BTreeMap::new()),
            None,
        );
        let actions = result
            .lines
            .iter()
            .filter(|line| line.starts_with("ACTION: warn"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            actions,
            vec![
                "ACTION: warn title=\"first\"".to_string(),
                "ACTION: warn title=\"second\"".to_string()
            ]
        );
        assert_eq!(
            result.fired,
            BTreeMap::from([("first".into(), 5), ("second".into(), 5)])
        );
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn parallel_prefix_is_emitted_while_a_later_gate_is_running() {
        let root = std::env::temp_dir().join(format!(
            "tick-hub-parallel-stream-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let started = root.join("second-started");
        let release = root.join("release-second");
        let finished = root.join("second-finished");

        let mut first = Reminder::new("first", Emit::action("warn", "first"));
        let mut first_gate = Gate::new(format!(
            "for unused in $(seq 1 200); do [ -e {} ] && exit 1; sleep 0.01; done; exit 75",
            started.display()
        ));
        first_gate.when = GateWhen::Failure;
        first_gate.parallel = true;
        first.gate = Some(first_gate);

        let mut second = Reminder::new("second", Emit::action("warn", "second"));
        let mut second_gate = Gate::new(format!(
            ": > {}; while [ ! -e {} ]; do sleep 0.01; done; : > {}",
            started.display(),
            release.display(),
            finished.display()
        ));
        second_gate.when = GateWhen::Failure;
        second_gate.parallel = true;
        second.gate = Some(second_gate);

        let config = TickConfig {
            reminders: vec![first, second],
            ..TickConfig::default()
        };
        let mut observed_running = false;
        let mut emit = |line: &str| {
            if line.starts_with("ACTION: warn") {
                observed_running = started.exists() && !finished.exists();
                std::fs::write(&release, b"release").unwrap();
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "reader closed"));
            }
            Ok(())
        };
        let result = run_tick_with_emit(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &crate::probes::SubprocessGateRunner::new(4),
            &FakeProbe(BTreeMap::new()),
            None,
            false,
            &mut emit,
        );
        assert!(result.is_err());
        assert!(
            observed_running,
            "the first verdict waited for the later gate"
        );
        assert!(
            finished.exists(),
            "the worker was not joined after write failure"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capture_interpolates_and_preserves_field_order() {
        let mut emit = Emit::action("triage", "{count} ready (> {threshold})");
        emit.fields.insert("threshold".into(), "5".into());
        let mut reminder = Reminder::new("backlog", emit);
        reminder.gate = Some(Gate {
            cmd: "count".into(),
            when: GateWhen::Always,
            capture: true,
            parallel: false,
            timeout_secs: None,
            relay: false,
        });
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([("count".into(), GateResult::completed(0, "count=7\n"))]),
            calls: Mutex::new(Vec::new()),
        };
        let probe = FakeProbe(BTreeMap::new());
        let result = run_tick(
            &config,
            &OpsState::default(),
            0,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(result
            .lines
            .contains(&"ACTION: triage threshold=5 count=7 title=\"7 ready (> 5)\"".to_string()));
        assert_eq!(result.fired.get("backlog"), Some(&0));
    }

    #[test]
    fn static_fields_can_interpolate_other_static_and_captured_fields() {
        let mut emit = Emit::action("triage", "{copy}/{live}");
        emit.fields.insert("base".into(), "7".into());
        emit.fields.insert("copy".into(), "{base}".into());
        emit.fields.insert("live".into(), "{count}".into());
        let captured = IndexMap::from([("count".into(), "3".into())]);
        assert_eq!(
            render_emit(&emit, &captured).unwrap(),
            "ACTION: triage base=7 copy=7 live=3 count=3 title=\"7/3\""
        );
    }

    #[test]
    fn captured_brace_value_is_literal_data() {
        // #2937: a filename holding {case} is data, not a template.
        let mut emit = Emit::action("triage", "failed {file}");
        emit.fields.insert("copy".into(), "{file}".into());
        emit.fields.insert("count".into(), "3".into());
        let captured = IndexMap::from([
            ("file".into(), "data/{case}.json".into()),
            ("case".into(), "should-not-expand".into()),
        ]);
        assert_eq!(
            render_emit(&emit, &captured).unwrap(),
            "ACTION: triage copy=data/{case}.json count=3 file=data/{case}.json case=should-not-expand title=\"failed data/{case}.json\""
        );
        let unknown = Emit::note("hi {missing}");
        assert_eq!(
            render_emit(&unknown, &captured).unwrap_err().placeholders,
            vec!["{missing}".to_string()]
        );
    }

    #[test]
    fn captured_values_honor_all_line_boundaries() {
        assert_eq!(
            parse_kv_lines("a=1\rb=2\u{b}c=3\u{85}d=4\u{2028}e=5"),
            IndexMap::<String, String>::from([
                ("a".into(), "1".into()),
                ("b".into(), "2".into()),
                ("c".into(), "3".into()),
                ("d".into(), "4".into()),
                ("e".into(), "5".into()),
            ])
        );
    }

    #[test]
    fn each_reminders_records_open_with_its_tick_header() {
        let mut status = Reminder::new("owner_status", Emit::action("owner-status", "report"));
        status.cadence_secs = 3540;
        let mut failing = Reminder::new("probe", Emit::action("probe", "probe"));
        failing.gate = Some(Gate::new("boom"));
        let mut quiet = Reminder::new("quiet", Emit::note("never shown"));
        let mut quiet_gate = Gate::new("quiet-gate");
        quiet_gate.when = crate::model::GateWhen::Failure;
        quiet.gate = Some(quiet_gate);
        let config = TickConfig {
            reminders: vec![status, failing, quiet],
            ..TickConfig::default()
        };
        let (mut gate, probe) = fakes();
        gate.outcomes.insert(
            "boom".into(),
            GateResult {
                returncode: 127,
                stdout: String::new(),
                ok: false,
                error: Some("not found".into()),
            },
        );
        let state = OpsState::default();
        let current = Some(state.tick_frequency_min + 1);
        let result = run_tick(
            &config,
            &state,
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            current,
        );
        let headers: Vec<(usize, &str)> = result
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.starts_with("[tick-hub: "))
            .map(|(index, line)| (index, line.as_str()))
            .collect();
        assert_eq!(
            headers.iter().map(|(_, line)| *line).collect::<Vec<_>>(),
            [
                "[tick-hub: ops-state · every tick]",
                "[tick-hub: owner_status · every 3540s]",
                "[tick-hub: probe · every tick]",
            ],
            "{:#?}",
            result.lines
        );
        // Each header stands directly above the records it introduces; a quiet reminder writes
        // neither.
        assert!(result.lines[headers[0].0 + 1].starts_with("ACTION: actualize-tick-frequency"));
        assert!(result.lines[headers[1].0 + 1].starts_with("ACTION: owner-status"));
        assert!(result.lines[headers[2].0 + 1].starts_with("ERROR: reminder probe"));
        assert_eq!(result.actions_emitted, 3);
    }

    #[test]
    fn a_pending_reports_suppressed_and_clean_lines_open_with_their_tick_header() {
        let mut bench = Reminder::new("bench", Emit::action("run-benchmark", "run"));
        bench.cadence_secs = 86400;
        bench.requires_flags.push("benchmark_enabled".into());
        let mut quiet = Reminder::new("quiet", Emit::note("never shown"));
        let mut quiet_gate = Gate::new("quiet-gate");
        quiet_gate.when = crate::model::GateWhen::Failure;
        quiet.gate = Some(quiet_gate);
        let config = TickConfig {
            reminders: vec![bench, quiet],
            ..TickConfig::default()
        };
        let state = OpsState {
            flags: BTreeMap::from([("benchmark_enabled".into(), FlagValue::Bool(false))]),
            ..OpsState::default()
        };
        let (gate, probe) = fakes();
        let result = run_tick_with_emit(
            &config,
            &state,
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
            true,
            &mut |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            result.lines[1..5],
            [
                "[tick-hub: bench · every 86400s]",
                "SUPPRESSED: bench did not run; required flag(s) not set: benchmark_enabled",
                "[tick-hub: quiet · every tick]",
                "CLEAN: quiet ran and found nothing to report",
            ],
            "{:#?}",
            result.lines
        );
    }

    #[test]
    fn flag_suppression_does_not_consume_cadence() {
        let mut reminder = Reminder::new("bench", Emit::action("run-benchmark", "refresh"));
        reminder.requires_flags.push("benchmark_enabled".into());
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let state = OpsState {
            flags: BTreeMap::from([("benchmark_enabled".into(), FlagValue::Bool(false))]),
            ..OpsState::default()
        };
        let (gate, probe) = fakes();
        let result = run_tick(&config, &state, 10, &BTreeMap::new(), &gate, &probe, None);
        assert!(!result
            .lines
            .iter()
            .any(|line| line.contains("run-benchmark")));
        assert!(!result.fired.contains_key("bench"));
    }

    #[test]
    fn gate_execution_failure_is_retried() {
        let mut reminder = Reminder::new("x", Emit::action("x", "x"));
        reminder.gate = Some(Gate::new("boom"));
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([("boom".into(), GateResult::failed("not found"))]),
            calls: Mutex::new(Vec::new()),
        };
        let probe = FakeProbe(BTreeMap::new());
        let result = run_tick(
            &config,
            &OpsState::default(),
            9,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(result.lines.iter().any(|line| {
            line == "ERROR: reminder x: gate command could not run ('boom'): not found"
        }));
        assert!(result
            .lines
            .iter()
            .any(|line| line.contains("reason=gate-execution-error")));
        assert_eq!(result.actions_emitted, 1);
        assert!(!result.fired.contains_key("x"));
    }

    fn partial_scan(capture: bool) -> Reminder {
        let mut emit = Emit::action("triage", "scan {finding}");
        emit.fields.insert("component".into(), "inventory".into());
        emit.fields.insert("outcome".into(), "stale".into());
        emit.fields.insert("detail".into(), "{finding}".into());
        let mut reminder = Reminder::new("scan", emit);
        reminder.cadence_secs = 3600;
        let mut gate = Gate::new("scan-cmd");
        gate.when = GateWhen::Always;
        gate.capture = capture;
        reminder.gate = Some(gate);
        reminder
    }

    fn incomplete(stdout: &str) -> GateResult {
        GateResult {
            returncode: -1,
            stdout: stdout.into(),
            ok: false,
            error: Some("timed out after 1s".into()),
        }
    }

    fn pending(config: &TickConfig, gate: &FakeGate) -> TickResult {
        run_tick_inner(
            config,
            &OpsState::default(),
            100,
            &BTreeMap::new(),
            gate,
            &FakeProbe(BTreeMap::new()),
            None,
            true,
            None,
        )
        .unwrap()
    }

    fn pending_incomplete(stdout: &str) -> TickResult {
        let config = TickConfig {
            reminders: vec![partial_scan(true)],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([("scan-cmd".into(), incomplete(stdout))]),
            calls: Mutex::new(Vec::new()),
        };
        pending(&config, &gate)
    }

    fn partial_lines(result: &TickResult) -> Vec<String> {
        result
            .lines
            .iter()
            .filter(|line| line.contains("outcome=PARTIAL"))
            .cloned()
            .collect()
    }

    #[test]
    fn timed_out_capture_keeps_complete_records_only() {
        let config = TickConfig {
            reminders: vec![partial_scan(true)],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([(
                "scan-cmd".into(),
                incomplete("finding=alpha\nfinding=beta\nfinding=gamma-truncated"),
            )]),
            calls: Mutex::new(Vec::new()),
        };
        let result = pending(&config, &gate);
        let partial: Vec<String> = result
            .lines
            .iter()
            .filter(|line| line.contains("outcome=PARTIAL"))
            .cloned()
            .collect();
        assert_eq!(
            partial,
            vec![
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=finding value=alpha title=\"PARTIAL gate=scan: incomplete gate record finding=alpha\"",
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=finding value=beta title=\"PARTIAL gate=scan: incomplete gate record finding=beta\"",
            ]
        );
        assert!(!result
            .lines
            .iter()
            .any(|line| line.contains("gamma") || line.contains("{finding}")));
        assert!(!result.lines.iter().any(|line| line.starts_with("CLEAN:")));
        let position = |needle: &str| {
            result
                .lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap()
        };
        assert!(position("[tick-hub: scan") < position("value=alpha"));
        assert!(position("value=beta") < position("ERROR: reminder scan:"));
        assert!(position("ERROR: reminder scan:") < position("outcome=NO-SIGNAL"));
        assert!(result.lines[position("ERROR: reminder scan:")].contains("timed out after 1s"));
        assert!(!result.fired.contains_key("scan"));
        assert_eq!(result.actions_emitted, 3);
    }

    #[test]
    fn partial_separator_cannot_forge_a_clean_line() {
        // #2942 tick-hub-partial-line-model: U+2028 is a line boundary in
        // the complete prefix, not value bytes, so the planted fragment
        // is its own partial record; the tab and information separator
        // left inside a value are collapsed before emission.
        let result = pending_incomplete(
            "summary=x\u{2028}CLEAN: other ran=yes\nnote=a\t\tb\u{1f}c\nfinding=gamma-truncated",
        );
        assert_eq!(
            partial_lines(&result),
            vec![
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=summary value=x title=\"PARTIAL gate=scan: incomplete gate record summary=x\"",
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=\"CLEAN: other ran\" value=yes title=\"PARTIAL gate=scan: incomplete gate record CLEAN: other ran=yes\"",
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=note value=\"a b c\" title=\"PARTIAL gate=scan: incomplete gate record note=a b c\"",
            ]
        );
        assert!(!result.lines.iter().any(|line| line.contains("gamma")));
        // Re-split the whole report as a line reader would: no piece of
        // any emitted line may start a clean record.
        let report = result.lines.join("\n");
        assert!(!split_lines(&report).any(|line| line.starts_with("CLEAN:")));
        assert!(!result.fired.contains_key("scan"));
        assert_eq!(result.actions_emitted, 4);
    }

    #[test]
    fn partial_bare_carriage_return_is_a_boundary_but_never_completeness() {
        let result = pending_incomplete("a=1\rb=2\nc=3\r");
        assert_eq!(
            partial_lines(&result),
            vec![
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=a value=1 title=\"PARTIAL gate=scan: incomplete gate record a=1\"",
                "ACTION: triage component=inventory outcome=PARTIAL gate=scan key=b value=2 title=\"PARTIAL gate=scan: incomplete gate record b=2\"",
            ]
        );
        assert!(!result.lines.iter().any(|line| line.contains("c=3")));
        // No `\n` at all: separators alone complete nothing.
        for stdout in ["a=1\rb=2\r", "summary=x\u{2028}CLEAN: other ran=yes"] {
            let result = pending_incomplete(stdout);
            assert!(partial_lines(&result).is_empty(), "{stdout:?}");
            assert!(!result.lines.iter().any(|line| line.starts_with("CLEAN:")));
        }
    }

    #[test]
    fn incomplete_gate_without_complete_capture_emits_no_partial() {
        for (reminder, stdout) in [
            (
                partial_scan(true),
                "# finding=hidden\nplain text\nfinding=gamma-truncated",
            ),
            (partial_scan(false), "finding=alpha\n"),
        ] {
            let config = TickConfig {
                reminders: vec![reminder],
                ..TickConfig::default()
            };
            let gate = FakeGate {
                outcomes: BTreeMap::from([("scan-cmd".into(), incomplete(stdout))]),
                calls: Mutex::new(Vec::new()),
            };
            let result = pending(&config, &gate);
            assert!(!result
                .lines
                .iter()
                .any(|line| line.contains("outcome=PARTIAL")));
            assert!(result
                .lines
                .iter()
                .any(|line| line.contains("outcome=NO-SIGNAL")));
            assert!(!result.lines.iter().any(|line| line.starts_with("CLEAN:")));
            assert!(!result.fired.contains_key("scan"));
            assert_eq!(result.actions_emitted, 1);
        }
    }

    #[test]
    fn quiet_dependent_of_incomplete_gate_is_unevaluable() {
        let mut dependent = Reminder::new(
            "dependent",
            Emit::action("warn", "dependent found a problem"),
        );
        let mut dependent_gate = Gate::new("dependent");
        dependent_gate.when = GateWhen::Failure;
        dependent.gate = Some(dependent_gate);
        dependent.depends_on = vec!["scan".into()];
        let config = TickConfig {
            reminders: vec![partial_scan(true), dependent],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([
                ("scan-cmd".into(), incomplete("finding=alpha\n")),
                ("dependent".into(), GateResult::completed(0, "")),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let result = pending(&config, &gate);
        assert!(result
            .lines
            .iter()
            .any(|line| line.contains("outcome=PARTIAL")));
        assert!(result
            .lines
            .iter()
            .any(|line| line
                .starts_with("NO_RESULT: dependent is unevaluable because dependency scan")));
        assert!(!result.lines.iter().any(|line| line.starts_with("CLEAN:")));
        assert!(result.fired.is_empty());
    }

    // --- COULD-NOT-DETERMINE, BOTH DIRECTIONS ---------------------------------
    //
    // The negative half is the point: a gate that cannot determine its
    // condition must be visibly distinct from one that checked and found
    // nothing. The positive halves prove the change is not inert -- a gate that
    // CAN determine still reports exactly what it reported before.

    fn gated(
        name: &str,
        cmd: &str,
        when: GateWhen,
        code: i32,
        stdout: &str,
    ) -> (TickConfig, FakeGate, FakeProbe) {
        let mut reminder = Reminder::new(name, Emit::action("warn", "{summary}"));
        let mut gate = Gate::new(cmd);
        gate.when = when;
        gate.capture = true;
        reminder.gate = Some(gate);
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let runner = FakeGate {
            outcomes: BTreeMap::from([(cmd.into(), GateResult::completed(code, stdout))]),
            calls: Mutex::new(Vec::new()),
        };
        (config, runner, FakeProbe(BTreeMap::new()))
    }

    #[test]
    fn unresolved_placeholder_is_refused_loudly_and_retried() {
        let (config, gate, probe) = gated("obligation", "check", GateWhen::Failure, 1, "");
        let result = run_tick(
            &config,
            &OpsState::default(),
            7,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        let actions = result
            .lines
            .iter()
            .filter(|line| line.starts_with("ACTION: "))
            .collect::<Vec<_>>();
        assert_eq!(actions.len(), 1, "{:?}", result.lines);
        assert!(actions[0].contains("outcome=NO-SIGNAL"));
        assert!(actions[0].contains("reason=unresolved-placeholder"));
        assert!(actions[0].contains("missing_placeholders=summary"));
        assert!(result.lines.iter().any(|line| {
            line == "ERROR: reminder obligation: refusing emission with unresolved placeholder(s): {summary}"
        }));
        let (count_key, first_key) = unresolved_render_state_keys("obligation");
        assert_eq!(result.fired.get(&count_key), Some(&1));
        assert_eq!(result.fired.get(&first_key), Some(&7));
        assert!(!result.fired.contains_key("obligation"));
        assert_eq!(result.actions_emitted, 1);
    }

    #[test]
    fn third_consecutive_unresolved_placeholder_adds_persistent_escalation() {
        // Mutation controls: >=3 -> >3 misses the third tick; resetting the first epoch on each
        // failure changes the asserted first_failure_epoch=100.
        let (config, gate, probe) = gated("obligation", "check", GateWhen::Failure, 1, "");
        let (count_key, first_key) = unresolved_render_state_keys("obligation");
        let mut fired = BTreeMap::new();
        for (index, now) in [100, 200, 300].into_iter().enumerate() {
            let consecutive = i64::try_from(index + 1).unwrap();
            let result = run_tick(
                &config,
                &OpsState::default(),
                now,
                &fired,
                &gate,
                &probe,
                None,
            );
            let actions = result
                .lines
                .iter()
                .filter(|line| line.starts_with("ACTION: "))
                .collect::<Vec<_>>();
            assert!(actions
                .iter()
                .any(|line| line.contains("reason=unresolved-placeholder")));
            assert_eq!(actions.len(), if consecutive < 3 { 1 } else { 2 });
            assert_eq!(result.actions_emitted, actions.len());
            if consecutive < 3 {
                assert!(!actions
                    .iter()
                    .any(|line| line.contains("consecutive_failures=")));
            } else {
                let repeated = actions
                    .iter()
                    .find(|line| line.contains("consecutive_failures="))
                    .expect("third failure escalation");
                assert!(repeated.contains("consecutive_failures=3"));
                assert!(repeated.contains("first_failure_epoch=100"));
                assert!(repeated.contains("missing_placeholders=summary"));
            }
            assert_eq!(result.fired.get(&count_key), Some(&consecutive));
            assert_eq!(result.fired.get(&first_key), Some(&100));
            assert!(!result.fired.contains_key("obligation"));
            fired = result.fired;
        }
    }

    #[test]
    fn any_later_non_render_failure_outcome_clears_render_failure_state() {
        // Mutation control: deleting any branch's clear call leaves one seeded key live.
        let (config, _, probe) = gated("obligation", "check", GateWhen::Failure, 1, "");
        let (count_key, first_key) = unresolved_render_state_keys("obligation");
        let prior = BTreeMap::from([(count_key.clone(), 4), (first_key.clone(), 10)]);
        for outcome in [
            GateResult::failed("not found"),
            GateResult::completed(NO_RESULT_EXIT, ""),
            GateResult::completed(0, ""),
            GateResult::completed(1, "summary=rendered\n"),
        ] {
            let gate = FakeGate {
                outcomes: BTreeMap::from([("check".into(), outcome)]),
                calls: Mutex::new(Vec::new()),
            };
            let result = run_tick(
                &config,
                &OpsState::default(),
                20,
                &prior,
                &gate,
                &probe,
                None,
            );
            assert!(!result.fired.contains_key(&count_key));
            assert!(!result.fired.contains_key(&first_key));
        }
    }

    #[test]
    fn removed_reminder_render_failure_state_is_pruned_without_touching_cadence() {
        let (count_key, first_key) = unresolved_render_state_keys("removed");
        let fired = BTreeMap::from([
            ("still-config-independent".into(), 7),
            (count_key, 4),
            (first_key, 10),
        ]);
        let (gate, probe) = fakes();
        let result = run_tick(
            &TickConfig::default(),
            &OpsState::default(),
            20,
            &fired,
            &gate,
            &probe,
            None,
        );
        assert_eq!(
            result.fired,
            BTreeMap::from([("still-config-independent".into(), 7)])
        );
    }

    #[test]
    fn no_evaluation_keeps_active_reminder_render_failure_state() {
        let reminder = Reminder::new("obligation", Emit::note("{summary}"));
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let (count_key, first_key) = unresolved_render_state_keys("obligation");
        let prior = BTreeMap::from([(count_key, 2), (first_key, 10)]);
        let (gate, probe) = fakes();
        let state = OpsState {
            enabled: false,
            ..OpsState::default()
        };
        let result = run_tick(&config, &state, 20, &prior, &gate, &probe, None);
        assert_eq!(result.fired, prior);
    }

    #[test]
    fn could_not_determine_renders_no_result_not_a_pass() {
        let (config, gate, probe) = gated(
            "watcher",
            "probe",
            GateWhen::Failure,
            NO_RESULT_EXIT,
            "summary=backend unreachable\n",
        );
        let result = run_tick(
            &config,
            &OpsState::default(),
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        let line = result
            .lines
            .iter()
            .find(|l| l.starts_with("NO_RESULT: "))
            .expect("a NO_RESULT line");
        assert!(line.contains("watcher"), "names the gate: {line}");
        assert!(
            line.contains("this is not a pass"),
            "distinct from a pass: {line}"
        );
        assert!(
            line.contains("backend unreachable"),
            "carries detail when present: {line}"
        );
        assert!(result
            .lines
            .iter()
            .any(|line| line.contains("reason=could-not-determine")));
        assert!(!result.lines.iter().any(|line| line.contains("{summary}")));
    }

    #[test]
    fn no_result_is_emittable_when_the_gate_printed_nothing() {
        // THE CORRELATED-FAILURE CASE. A gate that cannot determine its
        // condition is the one least likely to produce a usable summary=, so
        // the line must not depend on captured fields or on emit.title.
        let (config, gate, probe) = gated("mute", "probe", GateWhen::Failure, NO_RESULT_EXIT, "");
        let result = run_tick(
            &config,
            &OpsState::default(),
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        let line = result
            .lines
            .iter()
            .find(|l| l.starts_with("NO_RESULT: "))
            .expect("a NO_RESULT line");
        assert!(line.contains("mute"));
        assert!(
            !line.contains('{'),
            "must not leak an unresolved placeholder: {line}"
        );
    }

    #[test]
    fn no_result_does_not_consume_cadence() {
        let (config, gate, probe) = gated("retry", "probe", GateWhen::Failure, NO_RESULT_EXIT, "");
        let result = run_tick(
            &config,
            &OpsState::default(),
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(
            !result.fired.contains_key("retry"),
            "must re-announce next tick"
        );
    }

    #[test]
    fn no_result_is_not_reinterpreted_by_when_success() {
        // Under `when: success` a nonzero code means "quiet". Without the
        // pre-check, 75 would silently read as a clean pass -- the exact
        // collapse this change removes.
        let (config, gate, probe) = gated("s", "probe", GateWhen::Success, NO_RESULT_EXIT, "");
        let result = run_tick(
            &config,
            &OpsState::default(),
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(
            result.lines.iter().any(|l| l.starts_with("NO_RESULT: ")),
            "{:?}",
            result.lines
        );
    }

    #[test]
    fn positive_control_a_determinable_gate_is_unchanged() {
        // fires on real failure ...
        let (config, gate, probe) =
            gated("f", "probe", GateWhen::Failure, 1, "summary=real problem\n");
        let fired = run_tick(
            &config,
            &OpsState::default(),
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(fired
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: ") && l.contains("real problem")));
        assert!(!fired.lines.iter().any(|l| l.starts_with("NO_RESULT: ")));
        assert!(
            fired.fired.contains_key("f"),
            "a real verdict still consumes cadence"
        );
        // ... and stays quiet on a clean check.
        let (config, gate, probe) = gated("q", "probe", GateWhen::Failure, 0, "");
        let quiet = run_tick(
            &config,
            &OpsState::default(),
            10,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
        );
        assert!(!quiet
            .lines
            .iter()
            .any(|l| l.starts_with("ACTION: ") || l.starts_with("NO_RESULT: ")));
        assert!(quiet.fired.contains_key("q"));
    }

    fn dependency_probe(name: &str, dependencies: &[&str]) -> Reminder {
        let mut reminder = Reminder::new(
            name,
            Emit::action("warn", format!("{name} found a problem")),
        );
        let mut gate = Gate::new(name);
        gate.when = GateWhen::Failure;
        reminder.gate = Some(gate);
        reminder.depends_on = dependencies
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        reminder
    }

    #[test]
    fn foundation_no_result_marks_quiet_dependents_unevaluable() {
        let config = TickConfig {
            reminders: vec![
                dependency_probe("dependent", &["foundation"]),
                dependency_probe("independent", &[]),
                dependency_probe("foundation", &[]),
            ],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([
                (
                    "foundation".into(),
                    GateResult::completed(NO_RESULT_EXIT, ""),
                ),
                ("dependent".into(), GateResult::completed(0, "")),
                ("independent".into(), GateResult::completed(0, "")),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(
            *gate.calls.lock().unwrap(),
            vec!["dependent", "independent", "foundation"]
        );
        assert!(result.lines.iter().any(|line| line
            .starts_with("NO_RESULT: dependent is unevaluable because dependency foundation")));
        assert!(!result.fired.contains_key("dependent"));
        assert!(!result.fired.contains_key("foundation"));
        assert_eq!(result.fired.get("independent"), Some(&5));
    }

    #[test]
    fn dependency_never_suppresses_a_real_finding() {
        let config = TickConfig {
            reminders: vec![
                dependency_probe("foundation", &[]),
                dependency_probe("dependent", &["foundation"]),
            ],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([
                (
                    "foundation".into(),
                    GateResult::completed(NO_RESULT_EXIT, ""),
                ),
                ("dependent".into(), GateResult::completed(1, "")),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert!(result
            .lines
            .iter()
            .any(|line| line.contains("dependent found a problem")));
        assert!(!result
            .lines
            .iter()
            .any(|line| line.contains("dependent is unevaluable")));
        assert_eq!(result.fired.get("dependent"), Some(&5));
    }

    #[test]
    fn dependency_propagates_through_quiet_chain_only() {
        let config = TickConfig {
            reminders: vec![
                dependency_probe("foundation", &[]),
                dependency_probe("middle", &["foundation"]),
                dependency_probe("leaf", &["middle"]),
            ],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([
                (
                    "foundation".into(),
                    GateResult::completed(NO_RESULT_EXIT, ""),
                ),
                ("middle".into(), GateResult::completed(0, "")),
                ("leaf".into(), GateResult::completed(0, "")),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert!(result
            .lines
            .iter()
            .any(|line| line.contains("middle is unevaluable")));
        assert!(result
            .lines
            .iter()
            .any(|line| line.contains("leaf is unevaluable")));
    }

    #[test]
    fn empty_success_is_not_inferred_to_be_no_result() {
        let config = TickConfig {
            reminders: vec![
                dependency_probe("foundation", &[]),
                dependency_probe("dependent", &["foundation"]),
            ],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([
                ("foundation".into(), GateResult::completed(0, "")),
                ("dependent".into(), GateResult::completed(0, "")),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert!(!result
            .lines
            .iter()
            .any(|line| line.starts_with("NO_RESULT: ")));
        assert_eq!(
            result.fired,
            BTreeMap::from([("foundation".into(), 5), ("dependent".into(), 5)])
        );
    }

    struct RecordingGate {
        outcomes: BTreeMap<String, GateResult>,
        emitted: Arc<Mutex<Vec<String>>>,
        seen_at_call: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl GateRunner for RecordingGate {
        fn run(&self, cmd: &str, _timeout_secs: Option<u64>) -> GateResult {
            self.seen_at_call
                .lock()
                .unwrap()
                .push((cmd.to_string(), self.emitted.lock().unwrap().clone()));
            self.outcomes
                .get(cmd)
                .cloned()
                .unwrap_or_else(|| GateResult::completed(0, ""))
        }
    }

    #[test]
    fn independent_prefix_streams_before_a_later_dependency_group() {
        let config = TickConfig {
            reminders: vec![
                dependency_probe("independent", &[]),
                dependency_probe("dependent", &["foundation"]),
                dependency_probe("foundation", &[]),
            ],
            ..TickConfig::default()
        };
        let outcomes = BTreeMap::from([
            ("independent".into(), GateResult::completed(1, "")),
            ("dependent".into(), GateResult::completed(0, "")),
            (
                "foundation".into(),
                GateResult::completed(NO_RESULT_EXIT, ""),
            ),
        ]);
        let collected = run_tick_inner(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &FakeGate {
                outcomes: outcomes.clone(),
                calls: Mutex::new(Vec::new()),
            },
            &FakeProbe(BTreeMap::new()),
            None,
            true,
            None,
        )
        .unwrap();
        let emitted = Arc::new(Mutex::new(Vec::new()));
        let runner = RecordingGate {
            outcomes,
            emitted: Arc::clone(&emitted),
            seen_at_call: Mutex::new(Vec::new()),
        };
        let emitted_for_callback = Arc::clone(&emitted);
        let mut callback = move |line: &str| {
            emitted_for_callback.lock().unwrap().push(line.into());
            Ok(())
        };
        let streamed = run_tick_with_emit(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &runner,
            &FakeProbe(BTreeMap::new()),
            None,
            true,
            &mut callback,
        )
        .unwrap();

        let seen = runner.seen_at_call.lock().unwrap();
        let before_dependent = &seen.iter().find(|(cmd, _)| cmd == "dependent").unwrap().1;
        assert!(before_dependent
            .iter()
            .any(|line| line.contains("independent found a problem")));
        let before_foundation = &seen.iter().find(|(cmd, _)| cmd == "foundation").unwrap().1;
        assert!(!before_foundation
            .iter()
            .any(|line| line == "CLEAN: dependent ran and found nothing to report"));
        assert_eq!(*emitted.lock().unwrap(), collected.lines);
        assert_eq!(streamed, collected);
    }

    #[test]
    fn suppressed_verdict_keeps_config_order_between_runnable_gates() {
        let mut suppressed = Reminder::new("suppressed", Emit::action("warn", "suppressed"));
        suppressed.requires_flags.push("enabled".into());
        let config = TickConfig {
            reminders: vec![
                dependency_probe("first", &[]),
                suppressed,
                dependency_probe("third", &[]),
            ],
            ..TickConfig::default()
        };
        let gate = FakeGate {
            outcomes: BTreeMap::from([
                ("first".into(), GateResult::completed(1, "")),
                ("third".into(), GateResult::completed(1, "")),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let mut emitted = Vec::new();
        let result = run_tick_with_emit(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
            true,
            &mut |line| {
                emitted.push(line.to_string());
                Ok(())
            },
        )
        .unwrap();
        let verdicts = result
            .lines
            .iter()
            .filter(|line| line.starts_with("ACTION: warn") || line.starts_with("SUPPRESSED: "))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            verdicts,
            vec![
                "ACTION: warn title=\"first found a problem\"",
                "SUPPRESSED: suppressed did not run; required flag(s) not set: enabled",
                "ACTION: warn title=\"third found a problem\"",
            ]
        );
        assert_eq!(emitted, result.lines);
    }

    #[test]
    fn emission_failure_stops_the_tick() {
        let config = TickConfig {
            reminders: vec![dependency_probe("first", &[])],
            ..TickConfig::default()
        };
        let (gate, probe) = fakes();
        let error = run_tick_with_emit(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &probe,
            None,
            true,
            &mut |_| Err(io::Error::new(io::ErrorKind::BrokenPipe, "reader closed")),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(
            gate.calls.lock().unwrap().is_empty(),
            "evaluation must stop at the failed write"
        );
    }

    fn bounded(name: &str, bound: Option<i64>, after: Vec<AfterEdge>) -> Reminder {
        let mut reminder = Reminder::new(
            name,
            Emit::action(format!("run-{name}"), format!("do {name}")),
        );
        let mut gate = Gate::new(name);
        gate.when = GateWhen::Failure;
        reminder.gate = Some(gate);
        reminder.max_duration_secs = bound;
        reminder.after = after;
        reminder
    }

    fn gate_with(outcomes: &[(&str, i32)]) -> FakeGate {
        FakeGate {
            outcomes: outcomes
                .iter()
                .map(|(cmd, code)| (cmd.to_string(), GateResult::completed(*code, "")))
                .collect(),
            calls: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn deadline_skips_gates_that_do_not_fit_and_keeps_their_cadence() {
        let config = TickConfig {
            reminders: vec![
                bounded("a", Some(6), vec![]),
                bounded("b", Some(6), vec![]),
                bounded("c", Some(4), vec![]),
            ],
            deadline_secs: Some(10),
            ..TickConfig::default()
        };
        let gate = gate_with(&[("a", 1), ("b", 1), ("c", 1)]);
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(*gate.calls.lock().unwrap(), vec!["a", "c"]);
        assert!(result.lines.contains(&"SKIPPED: b did not run; declared bound 6s exceeds remaining tick budget 4s (tick deadline 10s)".to_string()));
        assert_eq!(
            result.fired,
            BTreeMap::from([("a".into(), 5), ("c".into(), 5)])
        );
        assert_eq!(result.actions_emitted, 2);
    }

    #[test]
    fn after_edge_orders_execution_against_config_order() {
        let config = TickConfig {
            reminders: vec![
                bounded("dependent", None, vec![AfterEdge::new("foundation")]),
                bounded("foundation", None, vec![]),
            ],
            ..TickConfig::default()
        };
        let gate = gate_with(&[("foundation", 1), ("dependent", 1)]);
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(*gate.calls.lock().unwrap(), vec!["foundation", "dependent"]);
        assert_eq!(result.fired.len(), 2);
    }

    #[test]
    fn skipped_prerequisite_skips_dependants_transitively_by_name() {
        let config = TickConfig {
            reminders: vec![
                bounded("foundation", Some(10), vec![]),
                bounded("dependent", None, vec![AfterEdge::new("foundation")]),
                bounded("leaf", None, vec![AfterEdge::new("dependent")]),
                bounded("independent", None, vec![]),
            ],
            deadline_secs: Some(5),
            ..TickConfig::default()
        };
        let gate = gate_with(&[("independent", 1)]);
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(*gate.calls.lock().unwrap(), vec!["independent"]);
        let skipped: Vec<&String> = result
            .lines
            .iter()
            .filter(|line| line.starts_with("SKIPPED: "))
            .collect();
        assert_eq!(skipped, vec![
            &"SKIPPED: foundation did not run; declared bound 10s exceeds remaining tick budget 5s (tick deadline 5s)".to_string(),
            &"SKIPPED: dependent did not run; prerequisite foundation was skipped".to_string(),
            &"SKIPPED: leaf did not run; prerequisite dependent was skipped".to_string(),
        ]);
        assert_eq!(result.fired, BTreeMap::from([("independent".into(), 5)]));
    }

    #[test]
    fn require_success_skips_after_no_result_but_order_only_still_runs() {
        let config = TickConfig {
            reminders: vec![
                bounded(
                    "strict",
                    None,
                    vec![AfterEdge::requiring_success("foundation")],
                ),
                bounded("loose", None, vec![AfterEdge::new("foundation")]),
                bounded("foundation", None, vec![]),
            ],
            ..TickConfig::default()
        };
        let gate = gate_with(&[("foundation", NO_RESULT_EXIT), ("loose", 1)]);
        let result = run_tick(
            &config,
            &OpsState::default(),
            5,
            &BTreeMap::new(),
            &gate,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(*gate.calls.lock().unwrap(), vec!["foundation", "loose"]);
        assert!(result.lines.contains(
            &"SKIPPED: strict did not run; prerequisite foundation did not succeed".to_string()
        ));
        assert!(!result.fired.contains_key("strict"));
        assert_eq!(result.fired.get("loose"), Some(&5));
    }

    // #2944 tick-hub-plan-due
    #[test]
    fn plan_due_lists_due_never_fired_and_every_tick_headers_only() {
        let cadenced = |name: &str, cadence_secs: i64| Reminder {
            cadence_secs,
            ..Reminder::new(name, Emit::note(name))
        };
        let mut due = cadenced("due", 3_600);
        // A gate is listed, never run: plan_due takes no runner to run it.
        due.gate = Some(Gate::new("false"));
        let phased = Reminder {
            cadence_offset_secs: Some(1_800),
            cadence_window_secs: Some(600),
            ..cadenced("phased_outside_window", 3_600)
        };
        let config = TickConfig {
            reminders: vec![
                due,
                cadenced("not_due", 3_600),
                cadenced("never", 7_200),
                cadenced("every", 0),
                phased,
            ],
            health_checks: vec![HealthCheck::new("fresh", "/f", 100)],
            ..TickConfig::default()
        };
        // At 3600: due hits its boundary, not_due is one second short,
        // and phased is past its window despite a full cadence elapsed.
        let fired = BTreeMap::from([
            ("due".into(), 0),
            ("not_due".into(), 1),
            ("phased_outside_window".into(), 0),
        ]);
        assert_eq!(
            plan_due(&config, &OpsState::default(), 3_600, &fired),
            [
                "[tick-hub: due · every 3600s]",
                "[tick-hub: never · every 7200s]",
                "[tick-hub: every · every tick]",
            ]
        );
        assert_eq!(
            fired,
            BTreeMap::from([
                ("due".into(), 0),
                ("not_due".into(), 1),
                ("phased_outside_window".into(), 0),
            ]),
            "planning must not advance fired state"
        );
        // Empty fired state is never-fired for all, phased included.
        assert_eq!(
            plan_due(&config, &OpsState::default(), 3_600, &BTreeMap::new()),
            [
                "[tick-hub: due · every 3600s]",
                "[tick-hub: not_due · every 3600s]",
                "[tick-hub: never · every 7200s]",
                "[tick-hub: every · every tick]",
                "[tick-hub: phased_outside_window · every 3600s at +1800s]",
            ]
        );
    }

    #[test]
    fn plan_due_excludes_missing_or_untruthy_flags_and_disabled_state() {
        let flagged = |name: &str, flags: &[&str]| Reminder {
            requires_flags: flags.iter().map(|flag| (*flag).to_string()).collect(),
            ..Reminder::new(name, Emit::note(name))
        };
        let config = TickConfig {
            reminders: vec![
                flagged("missing_flag", &["on", "absent"]),
                flagged("untruthy_flag", &["off"]),
                flagged("runnable", &["on"]),
                Reminder::new("plain", Emit::note("plain")),
            ],
            ..TickConfig::default()
        };
        let state = OpsState {
            flags: BTreeMap::from([
                ("on".into(), FlagValue::Bool(true)),
                ("off".into(), FlagValue::Bool(false)),
            ]),
            ..OpsState::default()
        };
        assert_eq!(
            plan_due(&config, &state, 10, &BTreeMap::new()),
            [
                "[tick-hub: runnable · every tick]",
                "[tick-hub: plain · every tick]",
            ],
            "not-runnable reminders get no header and no suppressed line"
        );
        let disabled = OpsState {
            enabled: false,
            ..state
        };
        assert_eq!(
            plan_due(&config, &disabled, 10, &BTreeMap::new()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn relay_gate_relays_valid_protocol_records_verbatim_and_counts_actions() {
        let mut reminder = Reminder::new("pr_scan", Emit::note(""));
        reminder.cadence_secs = 600;
        let mut gate = Gate::new("scan");
        gate.relay = true;
        reminder.gate = Some(gate);
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let stdout = concat!(
            "HEALTH: pr_scan ok age_secs=0 threshold_secs=600 detail=\"2 open\"\n",
            "ACTION: pr-review pr=11 title=\"review pr 11\"\n",
            "\n",
            "ACTION: pr-review pr=12 title=\"review pr 12\"\n",
            "NOTE: queue healthy\n",
            "ERROR: rate limit low\n",
        );
        let runner = FakeGate {
            outcomes: BTreeMap::from([("scan".into(), GateResult::completed(0, stdout))]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            1_000,
            &BTreeMap::new(),
            &runner,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(result.actions_emitted, 2);
        assert_eq!(result.fired.get("pr_scan"), Some(&1_000));
        assert_eq!(
            result.lines,
            vec![
                "NOTE: ops-state enabled=true tick_frequency_min=30",
                "[tick-hub: pr_scan · every 600s]",
                "HEALTH: pr_scan ok age_secs=0 threshold_secs=600 detail=\"2 open\"",
                "ACTION: pr-review pr=11 title=\"review pr 11\"",
                "ACTION: pr-review pr=12 title=\"review pr 12\"",
                "NOTE: queue healthy",
                "ERROR: rate limit low",
                "NOTE: emitted 2 instruction(s) this tick",
            ]
        );
    }

    #[test]
    fn relay_gate_collapses_non_protocol_lines_into_one_error_without_consuming_cadence() {
        let mut reminder = Reminder::new("chatty", Emit::note(""));
        reminder.cadence_secs = 600;
        let mut gate = Gate::new("chatty");
        gate.relay = true;
        reminder.gate = Some(gate);
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let stdout = concat!(
            "ACTION: keep-me id=1 title=\"still relayed\"\n",
            "Traceback (most recent call last):\n",
            "  File \"check.py\", line 1\n",
            "ValueError: boom\n",
        );
        let runner = FakeGate {
            outcomes: BTreeMap::from([("chatty".into(), GateResult::completed(0, stdout))]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            2_000,
            &BTreeMap::new(),
            &runner,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(result.actions_emitted, 1);
        assert!(!result.fired.contains_key("chatty"));
        let errors: Vec<_> = result
            .lines
            .iter()
            .filter(|line| line.starts_with("ERROR: "))
            .collect();
        assert_eq!(
            errors.len(),
            1,
            "all non-protocol lines collapse to one ERROR"
        );
        assert!(errors[0].contains("3 non-protocol lines"));
        assert!(errors[0].contains("Traceback (most recent call last):"));
        assert!(result
            .lines
            .iter()
            .any(|line| line == "ACTION: keep-me id=1 title=\"still relayed\""));
    }

    #[test]
    fn relay_gate_empty_stdout_is_quiet_and_nonzero_exit_under_success_is_error() {
        let mut quiet_r = Reminder::new("quiet_check", Emit::note(""));
        quiet_r.cadence_secs = 300;
        let mut qgate = Gate::new("quiet");
        qgate.relay = true;
        quiet_r.gate = Some(qgate);

        let mut crash_r = Reminder::new("crash_check", Emit::note(""));
        crash_r.cadence_secs = 300;
        let mut cgate = Gate::new("crash");
        cgate.relay = true;
        crash_r.gate = Some(cgate);

        let mut nr_r = Reminder::new("nr_check", Emit::note(""));
        nr_r.cadence_secs = 300;
        let mut ngate = Gate::new("nr");
        ngate.relay = true;
        nr_r.gate = Some(ngate);

        let config = TickConfig {
            reminders: vec![quiet_r, crash_r, nr_r],
            ..TickConfig::default()
        };
        let runner = FakeGate {
            outcomes: BTreeMap::from([
                ("quiet".into(), GateResult::completed(0, "   \n\n")),
                ("crash".into(), GateResult::completed(2, "")),
                (
                    "nr".into(),
                    GateResult::completed(NO_RESULT_EXIT, "summary=upstream offline\n"),
                ),
            ]),
            calls: Mutex::new(Vec::new()),
        };
        let mut collected = Vec::new();
        let result = run_tick_with_emit(
            &config,
            &OpsState::default(),
            3_000,
            &BTreeMap::new(),
            &runner,
            &FakeProbe(BTreeMap::new()),
            None,
            true,
            &mut |line| {
                collected.push(line.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(result.fired.get("quiet_check"), Some(&3_000));
        assert!(!result.fired.contains_key("crash_check"));
        assert!(!result.fired.contains_key("nr_check"));
        assert!(collected
            .iter()
            .any(|l| l == "CLEAN: quiet_check ran and found nothing to report"));
        assert!(
            collected
                .iter()
                .any(|l| l
                    .starts_with("ERROR: reminder crash_check: relay gate exited with status 2"))
        );
        assert!(collected.iter().any(|l| l.contains("upstream offline")));
    }

    #[test]
    fn relay_gate_when_always_relays_on_nonzero_exit() {
        let mut reminder = Reminder::new("always_relay", Emit::note(""));
        let mut gate = Gate::new("check");
        gate.when = GateWhen::Always;
        gate.relay = true;
        reminder.gate = Some(gate);
        let config = TickConfig {
            reminders: vec![reminder],
            ..TickConfig::default()
        };
        let runner = FakeGate {
            outcomes: BTreeMap::from([(
                "check".into(),
                GateResult::completed(1, "ACTION: fix-it title=\"found issue\"\n"),
            )]),
            calls: Mutex::new(Vec::new()),
        };
        let result = run_tick(
            &config,
            &OpsState::default(),
            4_000,
            &BTreeMap::new(),
            &runner,
            &FakeProbe(BTreeMap::new()),
            None,
        );
        assert_eq!(result.actions_emitted, 1);
        assert_eq!(result.fired.get("always_relay"), Some(&4_000));
        assert!(result
            .lines
            .iter()
            .any(|l| l == "ACTION: fix-it title=\"found issue\""));
    }
}
