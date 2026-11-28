//! Main green hours (time-green form A): how green the landing
//! branch was over a window, the durable daily measure.
//!
//! Behaviour mirrors the authority's implementation exactly,
//! including its precision notes, with every consumer-specific
//! value arriving as configuration:
//!
//! - `commit-state` (v2, default): every first-parent commit is a
//!   state from its push time (push records when supplied, else
//!   committer-time estimates kept in first-parent order), classified
//!   GREEN / MILD RED / RED / FLAKY from full validations of exactly
//!   that commit ([`crate::full_cover::is_full_selection`] is the one
//!   full-validation rule), neighbour-filled on agreement, else
//!   UNKNOWN; extra classification rows fill only unclassified
//!   commits. The tip's state integrates into the five hour buckets
//!   plus longest red stretch (RED + MILD RED) and current streak.
//! - `tip-at-finish` (v1, kept for comparison): an hour takes the
//!   verdict of the newest full validation whose target was the tip
//!   at its finish time.
//!
//! Mild red is inferred from matrix counters only, exactly as the
//! authority does: a failed run with a journal, matrix steps
//! present, and no failed matrix node is MILD RED regardless of
//! other failures; a missing journal is RED. Exit 0 when measured,
//! 2 when the inputs are unreadable. Nothing here gates anything:
//! it is a reported measurement only.

use crate::full_cover::{
    full_nodes_at, is_full_selection, planned_nodes_from_journal, FullNodesCache,
};
use crate::verdict::parse_event_time;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One measured line: a validate kind against its own repository's
/// first-parent branch. Lines are never merged into one number.
#[derive(Clone, Debug, PartialEq)]
pub struct LineConfig {
    /// Display name for the line (also its daily-record team slug
    /// source is `team`, not this name).
    pub name: String,
    /// Validate kind whose run records count for this line.
    pub kind: String,
    /// Checkout whose `origin/<branch>` history is measured.
    pub repo: PathBuf,
    /// Landing branch name.
    pub branch: String,
}

/// Everything one green-hours measurement consults, as data.
#[derive(Clone, Debug, PartialEq)]
pub struct GreenHoursConfig {
    /// Team name stamped on the typed daily aggregate.
    pub team: String,
    /// Directory of run-record JSON files (one object per file).
    pub runs_dir: PathBuf,
    /// Root under which per-run artifacts (journals) live.
    pub artifacts_dir: PathBuf,
    /// Primary line, then any extra lines, measured in order.
    pub lines: Vec<LineConfig>,
    /// Which rule's numbers headline the render.
    pub rule: Rule,
    /// Push-records file (JSON array or JSONL), when supplied.
    pub push_records: Option<PathBuf>,
    /// Extra classifications JSONL, when supplied.
    pub classifications: Option<PathBuf>,
    /// Repository-relative DAG file for label-cover evidence.
    pub full_dag_path: Option<String>,
    /// DAG step label naming full nodes.
    pub full_label: String,
    /// Journal step-name prefix naming matrix nodes.
    pub matrix_prefix: String,
    /// Record field naming the run's journal directory.
    pub journal_dir_field: String,
    /// Journal layout under the artifacts dir: a relative template
    /// with `{run}` for the run name, producing the journal file's
    /// directory (the file itself is always `journal.jsonl`).
    pub journal_layout: String,
    /// Where the typed daily aggregate is appended, when set.
    pub daily_spool: Option<PathBuf>,
    /// Git remote whose branch histories are measured.
    pub remote: String,
}

/// Headline rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// v2 (default): tip state from per-commit classification.
    CommitState,
    /// v1, kept for comparison.
    TipAtFinish,
}

impl Rule {
    /// Wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CommitState => "commit-state",
            Self::TipAtFinish => "tip-at-finish",
        }
    }
}

type Record = serde_json::Map<String, serde_json::Value>;

fn field_str<'a>(record: &'a Record, key: &str) -> Option<&'a str> {
    record.get(key).and_then(|v| v.as_str())
}

/// Parse a timestamp the authority's way: an offset-naive value is
/// read as UTC, never refused for naivety.
pub fn parse_time_micros(text: Option<&str>) -> Option<i64> {
    let text = text?;
    if text.is_empty() {
        return None;
    }
    if let Some(micros) = parse_event_time(text) {
        return Some(micros);
    }
    // Naive (no offset designator after the time): read as UTC.
    let naive = format!("{text}Z");
    parse_event_time(&naive)
}

fn micros_to_secs(micros: i64) -> f64 {
    micros as f64 / 1_000_000.0
}

/// `YYYY-MM-DD HH:MM UTC`, or `none`.
pub fn fmt_time(micros: Option<i64>) -> String {
    let Some(micros) = micros else {
        return "none".to_owned();
    };
    let secs = micros.div_euclid(1_000_000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's inverse).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        tod / 3600,
        (tod % 3600) / 60
    )
}

/// The run's validated target: first non-empty of the known fields.
pub fn run_target(record: &Record) -> Option<&str> {
    ["target", "materialized_target", "commit"]
        .iter()
        .find_map(|key| field_str(record, key).filter(|v| !v.is_empty()))
}

/// The one journal locator for a run (cover and verdict split read
/// the same journal): the record's own journal-dir field wins,
/// else the configured artifacts layout by run name.
pub fn journal_path(
    record: &Record,
    artifacts_dir: &Path,
    journal_dir_field: &str,
    journal_layout: &str,
) -> PathBuf {
    if let Some(dir) = field_str(record, journal_dir_field) {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("journal.jsonl");
        }
    }
    let run_name = record
        .get("_run_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    artifacts_dir
        .join(journal_layout.replace("{run}", run_name))
        .join("journal.jsonl")
}

/// Load run records of exactly one kind, stamping `_full` through
/// the one full-validation predicate. Unreadable and non-object
/// files are skipped, as the authority skips them.
#[allow(clippy::too_many_arguments)]
pub fn load_runs(
    runs_dir: &Path,
    kind: &str,
    artifacts_dir: Option<&Path>,
    repo: Option<&Path>,
    full_dag_path: Option<&str>,
    full_label: &str,
    journal_dir_field: &str,
    journal_layout: &str,
) -> Vec<Record> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(runs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json") {
                paths.push(path);
            }
        }
    }
    paths.sort();
    let mut cache = FullNodesCache::new();
    let mut runs = Vec::new();
    for path in paths {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(mut record) = value.as_object().cloned() else {
            continue;
        };
        if field_str(&record, "kind") != Some(kind) {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        record.insert(
            "_record_file".to_owned(),
            serde_json::Value::String(
                path.file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
        );
        record.insert("_run_name".to_owned(), serde_json::Value::String(stem));
        let selection = field_str(&record, "selection_mode");
        let (full_nodes, planned) = if selection == Some("label") {
            match (artifacts_dir, repo, full_dag_path) {
                (Some(artifacts), Some(repo), Some(dag_path)) => {
                    let planned = planned_nodes_from_journal(&journal_path(
                        &record,
                        artifacts,
                        journal_dir_field,
                        journal_layout,
                    ));
                    let full = run_target(&record).and_then(|target| {
                        full_nodes_at(repo, target, dag_path, full_label, &mut cache)
                    });
                    (full, planned)
                }
                _ => (None, None),
            }
        } else {
            (None, None)
        };
        let full = is_full_selection(selection, full_nodes.as_ref(), planned.as_ref());
        record.insert("_full".to_owned(), serde_json::Value::Bool(full));
        runs.push(record);
    }
    runs
}

/// Load push records (JSON array, one object, or JSONL) read-only.
pub fn load_push_records(path: &Path) -> Result<Vec<Record>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read push records {}: {e}", path.display()))?;
    let rows: Vec<serde_json::Value> = match serde_json::from_str(&text) {
        Ok(serde_json::Value::Array(rows)) => rows,
        Ok(single @ serde_json::Value::Object(_)) => vec![single],
        _ => {
            let mut rows = Vec::new();
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                rows.push(
                    serde_json::from_str(line)
                        .map_err(|e| format!("cannot read push records {}: {e}", path.display()))?,
                );
            }
            rows
        }
    };
    let mut out: Vec<Record> = Vec::new();
    for row in rows {
        match row.as_object() {
            Some(object) => out.push(object.clone()),
            None => {
                return Err(format!(
                    "push records {} must contain JSON objects",
                    path.display()
                ))
            }
        }
    }
    Ok(out)
}

/// Stamp `(before, after]` ranges with their push time, preserving
/// first-parent order; uncovered commits keep committer-time
/// estimates bounded by known push times and neighbours.
pub fn apply_push_times(
    history: &[(f64, String)],
    pushes: &[Record],
    branch: &str,
) -> Result<Vec<(f64, String)>, String> {
    let positions: BTreeMap<&str, usize> = history
        .iter()
        .enumerate()
        .map(|(i, (_ts, sha))| (sha.as_str(), i))
        .collect();
    let mut landed: BTreeMap<String, f64> = BTreeMap::new();
    let wanted_ref = format!("refs/heads/{branch}");
    for row in pushes {
        if field_str(row, "ref").unwrap_or(&wanted_ref) != wanted_ref {
            continue;
        }
        let (Some(before_sha), Some(after_sha)) =
            (field_str(row, "before"), field_str(row, "after"))
        else {
            return Err("push record must contain before and after SHAs".to_owned());
        };
        let after = positions.get(after_sha).copied();
        let before: Option<i64> = if before_sha == "0".repeat(40) {
            Some(-1)
        } else {
            positions.get(before_sha).map(|i| *i as i64)
        };
        let (Some(after), Some(before)) = (after, before) else {
            continue;
        };
        if before >= after as i64 {
            continue;
        }
        let Some(when) = parse_time_micros(field_str(row, "timestamp")) else {
            return Err(format!(
                "push record for {after_sha} has no valid timestamp"
            ));
        };
        let when = micros_to_secs(when);
        for (_ts, sha) in &history[(before + 1) as usize..=after] {
            let entry = landed.entry(sha.clone()).or_insert(when);
            *entry = entry.min(when);
        }
    }
    let mut bounded: Vec<(f64, String)> = Vec::new();
    let mut upper = f64::INFINITY;
    for (ts, sha) in history.iter().rev() {
        let ts = if let Some(at) = landed.get(sha) {
            upper = *at;
            upper
        } else {
            ts.min(upper)
        };
        bounded.push((ts, sha.clone()));
    }
    let mut result: Vec<(f64, String)> = Vec::new();
    let mut previous = f64::NEG_INFINITY;
    for (ts, sha) in bounded.into_iter().rev() {
        if landed.contains_key(&sha) && ts < previous {
            return Err("push timestamps contradict first-parent order".to_owned());
        }
        let ts = previous.max(ts);
        result.push((ts, sha.clone()));
        previous = ts;
    }
    Ok(result)
}

/// `(land seconds, sha)` for `origin/<branch>`, oldest first-parent
/// first, from committer times and push records when supplied.
pub fn main_history(
    repo: &Path,
    branch: &str,
    remote: &str,
    push_records: Option<&Path>,
) -> Result<Vec<(f64, String)>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "rev-list",
            "--first-parent",
            "--reverse",
            "--format=%ct %H",
            &format!("{remote}/{branch}"),
        ])
        .output()
        .map_err(|e| format!("cannot read main history: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot read main history: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut rows: Vec<(f64, String)> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 2
            && !parts[0].is_empty()
            && parts[0].bytes().all(|b| b.is_ascii_digit())
            && parts[1].len() == 40
        {
            if let Ok(ts) = parts[0].parse::<i64>() {
                rows.push((ts as f64, parts[1].to_owned()));
            }
        }
    }
    let pushes = match push_records {
        Some(path) => load_push_records(path)?,
        None => Vec::new(),
    };
    apply_push_times(&rows, &pushes, branch)
}

fn tip_at(history: &[(f64, String)], when_secs: f64) -> Option<&str> {
    let index = history.partition_point(|(t, _)| *t <= when_secs);
    if index == 0 {
        None
    } else {
        Some(history[index - 1].1.as_str())
    }
}

fn is_main_at_finish(record: &Record, history: &[(f64, String)]) -> bool {
    let Some(finished) = parse_time_micros(field_str(record, "finished_at")) else {
        return false;
    };
    let Some(target) = run_target(record) else {
        return false;
    };
    match tip_at(history, micros_to_secs(finished)) {
        Some(tip) => tip == target || (target.len() >= 7 && tip.starts_with(target)),
        None => false,
    }
}

/// `(matrix_failed, other_failed, matrix_steps)` from a run journal,
/// or `None` when the journal proves nothing (unreadable, or no
/// step-end events at all).
pub fn failed_node_split(
    record: &Record,
    artifacts_dir: &Path,
    matrix_prefix: &str,
    journal_dir_field: &str,
    journal_layout: &str,
) -> Option<(i64, i64, i64)> {
    let journal = journal_path(record, artifacts_dir, journal_dir_field, journal_layout);
    let text = std::fs::read_to_string(&journal).ok()?;
    let (mut matrix_failed, mut other_failed, mut matrix_steps) = (0_i64, 0_i64, 0_i64);
    let mut seen = false;
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if event.get("event").and_then(|v| v.as_str()) != Some("step_end") {
            continue;
        }
        seen = true;
        let step = event.get("step").and_then(|v| v.as_str()).unwrap_or("");
        // Python truthiness: False/None/0/""/empty containers are not ok.
        let ok = match event.get("ok") {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
            Some(serde_json::Value::String(s)) => !s.is_empty(),
            Some(serde_json::Value::Array(a)) => !a.is_empty(),
            Some(serde_json::Value::Object(o)) => !o.is_empty(),
            _ => false,
        };
        if step.starts_with(matrix_prefix) {
            matrix_steps += 1;
            if !ok {
                matrix_failed += 1;
            }
        } else if !ok {
            other_failed += 1;
        }
    }
    if seen {
        Some((matrix_failed, other_failed, matrix_steps))
    } else {
        None
    }
}

/// The lexicon state of one full validate of exactly one commit.
pub fn validate_verdict(
    record: &Record,
    artifacts_dir: &Path,
    matrix_prefix: &str,
    journal_dir_field: &str,
    journal_layout: &str,
) -> Option<&'static str> {
    match field_str(record, "final_validate_status") {
        Some("PASSED") => Some("GREEN"),
        Some("FAILED") => {
            match failed_node_split(
                record,
                artifacts_dir,
                matrix_prefix,
                journal_dir_field,
                journal_layout,
            ) {
                None => Some("RED"),
                Some((matrix_failed, _other, matrix_steps)) => {
                    if matrix_steps == 0 || matrix_failed > 0 {
                        Some("RED")
                    } else {
                        Some("MILD RED")
                    }
                }
            }
        }
        _ => None,
    }
}

/// Extra verdict rows (bisect results): commit -> (verdict, source).
pub fn load_classifications(
    path: Option<&Path>,
) -> Result<BTreeMap<String, (String, String)>, String> {
    let mut rows: BTreeMap<String, (String, String)> = BTreeMap::new();
    let Some(path) = path else { return Ok(rows) };
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read classifications {}: {e}", path.display()))?;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("cannot read classifications {}: {e}", path.display()))?;
        let (Some(commit), Some(verdict)) = (
            row.get("commit").and_then(|v| v.as_str()),
            row.get("verdict").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        if verdict == "GREEN" || verdict == "RED" {
            let source = row
                .get("source")
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| "unknown".to_owned());
            rows.insert(commit.to_owned(), (verdict.to_owned(), source));
        }
    }
    Ok(rows)
}

/// One first-parent commit's classified state.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitState {
    /// Commit id.
    pub sha: String,
    /// Land time (epoch seconds).
    pub land_ts: f64,
    /// GREEN / MILD RED / RED / FLAKY / UNKNOWN.
    pub verdict: String,
    /// `full-validate`, the extra row's source, or `filled`.
    pub source: String,
}

/// Classify each first-parent commit (history order, oldest first).
pub fn classify_commits(
    history: &[(f64, String)],
    finished: &[Record],
    extra: &BTreeMap<String, (String, String)>,
    artifacts_dir: &Path,
    matrix_prefix: &str,
    journal_dir_field: &str,
    journal_layout: &str,
) -> Vec<CommitState> {
    let history_shas: Vec<&str> = history.iter().map(|(_, s)| s.as_str()).collect();
    let mut by_target: BTreeMap<String, std::collections::BTreeSet<&'static str>> = BTreeMap::new();
    for record in finished {
        let Some(target) = run_target(record) else {
            continue;
        };
        let Some(verdict) = validate_verdict(
            record,
            artifacts_dir,
            matrix_prefix,
            journal_dir_field,
            journal_layout,
        ) else {
            continue;
        };
        let sha = if history_shas.contains(&target) {
            Some(target.to_owned())
        } else {
            history_shas
                .iter()
                .find(|s| s.starts_with(target))
                .map(|s| (*s).to_owned())
        };
        if let Some(sha) = sha {
            by_target.entry(sha).or_default().insert(verdict);
        }
    }
    let mut states: Vec<CommitState> = Vec::new();
    for (ts, sha) in history {
        let empty = std::collections::BTreeSet::new();
        let seen = by_target.get(sha).unwrap_or(&empty);
        let (verdict, source) = if seen.contains("GREEN") && seen.len() > 1 {
            (Some("FLAKY"), "full-validate")
        } else if seen.contains("GREEN") {
            (Some("GREEN"), "full-validate")
        } else if seen.contains("RED") {
            (Some("RED"), "full-validate")
        } else if seen.contains("MILD RED") {
            (Some("MILD RED"), "full-validate")
        } else if let Some((v, src)) = extra.get(sha) {
            (Some(v.as_str()), src.as_str())
        } else {
            (None, "")
        };
        states.push(CommitState {
            sha: sha.clone(),
            land_ts: *ts,
            verdict: verdict.unwrap_or("").to_owned(),
            source: source.to_owned(),
        });
    }
    let classified: Vec<usize> = states
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.verdict.is_empty())
        .map(|(i, _)| i)
        .collect();
    for pair in classified.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        if states[left].verdict == states[right].verdict {
            let fill = states[left].verdict.clone();
            for state in states.iter_mut().take(right).skip(left + 1) {
                state.verdict.clone_from(&fill);
                state.source = "filled".to_owned();
            }
        }
    }
    for state in states.iter_mut() {
        if state.verdict.is_empty() {
            state.verdict = "UNKNOWN".to_owned();
        }
    }
    states
}

/// The v2 integration numbers over one window.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitStateMeasure {
    /// Hours the tip was GREEN.
    pub green_hours: f64,
    /// Hours RED.
    pub red_hours: f64,
    /// Hours MILD RED.
    pub mild_red_hours: f64,
    /// Hours FLAKY.
    pub flaky_hours: f64,
    /// Hours UNKNOWN.
    pub unknown_hours: f64,
    /// Longest RED+MILD RED stretch.
    pub longest_red_hours: f64,
    /// State at window end.
    pub current_state: String,
    /// How long the current state has held at window end.
    pub current_streak_hours: f64,
}

/// Integrate the main tip's classified state over the window
/// (epoch seconds). Earlier commits in one push were never the tip
/// for a positive span and must not interrupt a streak.
pub fn measure_commit_state(
    states: &[CommitState],
    start_ts: f64,
    end_ts: f64,
) -> CommitStateMeasure {
    let mut segments: Vec<(f64, String)> = states
        .iter()
        .map(|s| (s.land_ts, s.verdict.clone()))
        .collect();
    segments.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    // dict(segments).items(): last verdict per land time wins, order
    // by first insertion of each key (keys are sorted already).
    let mut deduped: Vec<(f64, String)> = Vec::new();
    for (ts, verdict) in segments {
        if let Some(last) = deduped.last_mut() {
            if last.0 == ts {
                last.1 = verdict;
                continue;
            }
        }
        deduped.push((ts, verdict));
    }
    let segments = deduped;
    let state_at = |ts: f64| -> String {
        let mut verdict = "UNKNOWN".to_owned();
        for (from_ts, state) in &segments {
            if *from_ts > ts {
                break;
            }
            verdict.clone_from(state);
        }
        verdict
    };
    let mut totals: [(&str, f64); 5] = [
        ("GREEN", 0.0),
        ("RED", 0.0),
        ("MILD RED", 0.0),
        ("FLAKY", 0.0),
        ("UNKNOWN", 0.0),
    ];
    let mut points: Vec<f64> = vec![start_ts, end_ts];
    for (t, _) in &segments {
        if *t > start_ts && *t < end_ts {
            points.push(*t);
        }
    }
    points.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    points.dedup();
    let (mut longest_red, mut red_run) = (0.0_f64, 0.0_f64);
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let state = state_at(a);
        for (name, total) in totals.iter_mut() {
            if *name == state {
                *total += b - a;
            }
        }
        if state == "RED" || state == "MILD RED" {
            red_run += b - a;
            longest_red = longest_red.max(red_run);
        } else {
            red_run = 0.0;
        }
    }
    let current = state_at(end_ts);
    let mut streak_start = 0.0_f64;
    for (from_ts, state) in &segments {
        if *from_ts <= end_ts && *state == current {
            if streak_start == 0.0 {
                streak_start = *from_ts;
            }
        } else if *from_ts <= end_ts {
            streak_start = 0.0;
        }
    }
    let hours = |name: &str| {
        totals
            .iter()
            .find(|(n, _)| *n == name)
            .map_or(0.0, |(_, t)| *t / 3600.0)
    };
    CommitStateMeasure {
        green_hours: hours("GREEN"),
        red_hours: hours("RED"),
        mild_red_hours: hours("MILD RED"),
        flaky_hours: hours("FLAKY"),
        unknown_hours: hours("UNKNOWN"),
        longest_red_hours: longest_red / 3600.0,
        current_state: current,
        current_streak_hours: if streak_start != 0.0 {
            (end_ts - streak_start) / 3600.0
        } else {
            (end_ts - start_ts) / 3600.0
        },
    }
}

/// One failed run in the rendered detail list.
#[derive(Clone, Debug, PartialEq)]
pub struct FailedRun {
    /// Finish time (epoch microseconds).
    pub finished_micros: i64,
    /// Recorded status string.
    pub status: Option<String>,
    /// Target, truncated to 12 chars for display.
    pub target: String,
    /// Whether the target was the main tip at finish time.
    pub main_tip: bool,
    /// Failed-node split, when the journal proves anything.
    pub split: Option<(i64, i64, i64)>,
    /// Run name.
    pub run: String,
}

/// One line's full measurement over a window.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasureResult {
    /// Branch measured.
    pub branch: String,
    /// Validate kind measured.
    pub kind: String,
    /// Display name of the line.
    pub line: String,
    /// Land-time source description for the render header.
    pub land_time_source: String,
    /// Headline green hours under the selected rule.
    pub green_hours: f64,
    /// Headline red hours under the selected rule.
    pub red_hours: f64,
    /// Headline unknown hours under the selected rule.
    pub unknown_hours: f64,
    /// Passed full validations finished in window.
    pub passed_in_window: usize,
    /// Failed full validations finished in window (render detail).
    pub failed_runs: Vec<FailedRun>,
    /// Started in window, never finished.
    pub incomplete_in_window: usize,
    /// Finished in window without a verdict.
    pub no_verdict_in_window: usize,
    /// Non-full records without a status, excluded but counted.
    pub unprofiled_no_verdict: usize,
    /// Full validations finished in window.
    pub finished_in_window: usize,
    /// Of those, targeted at the tip at finish time.
    pub main_finished_in_window: usize,
    /// Newest green main-tip validation at or before window end:
    /// (finished micros, target).
    pub last_green_main: Option<(i64, String)>,
    /// The v2 numbers (always computed).
    pub v2: CommitStateMeasure,
    /// Rule the headline numbers use.
    pub rule: Rule,
}

/// Measure one line over `[start_micros, end_micros]`.
#[allow(clippy::too_many_arguments)]
pub fn measure(
    config: &GreenHoursConfig,
    line: &LineConfig,
    remote: &str,
    start_micros: i64,
    end_micros: i64,
) -> Result<MeasureResult, String> {
    let start = micros_to_secs(start_micros);
    let end = micros_to_secs(end_micros);
    let history = main_history(
        &line.repo,
        &line.branch,
        remote,
        config.push_records.as_deref(),
    )?;
    let all_runs = load_runs(
        &config.runs_dir,
        &line.kind,
        Some(&config.artifacts_dir),
        Some(&line.repo),
        config.full_dag_path.as_deref(),
        &config.full_label,
        &config.journal_dir_field,
        &config.journal_layout,
    );
    let runs: Vec<&Record> = all_runs
        .iter()
        .filter(|r| r.get("_full") == Some(&serde_json::Value::Bool(true)))
        .collect();
    let unprofiled_no_verdict = all_runs
        .iter()
        .filter(|r| {
            r.get("_full") != Some(&serde_json::Value::Bool(true))
                && field_str(r, "final_validate_status").is_none_or(|s| s.is_empty())
                && parse_time_micros(field_str(r, "finished_at"))
                    .is_some_and(|fa| start_micros <= fa && fa <= end_micros)
        })
        .count();
    let mut finished: Vec<Record> = Vec::new();
    let mut incomplete = 0_usize;
    let mut no_verdict = 0_usize;
    for record in &runs {
        let finished_at = parse_time_micros(field_str(record, "finished_at"));
        let started_at = parse_time_micros(field_str(record, "started_at"));
        let status = field_str(record, "final_validate_status");
        if let (Some(fa), Some(_)) = (finished_at, status.filter(|s| !s.is_empty())) {
            let mut record = (*record).clone();
            record.insert(
                "_finished".to_owned(),
                serde_json::json!(micros_to_secs(fa)),
            );
            let main = is_main_at_finish(&record, &history);
            record.insert("_main".to_owned(), serde_json::Value::Bool(main));
            finished.push(record);
        } else if finished_at.is_some_and(|fa| start_micros <= fa && fa <= end_micros) {
            no_verdict += 1;
        } else if started_at.is_some_and(|sa| start_micros <= sa && sa <= end_micros) {
            incomplete += 1;
        }
    }
    let finished_secs =
        |r: &Record| -> f64 { r.get("_finished").and_then(|v| v.as_f64()).unwrap_or(0.0) };
    let in_window: Vec<&Record> = finished
        .iter()
        .filter(|r| {
            let fa = finished_secs(r) * 1_000_000.0;
            fa >= start_micros as f64 && fa <= end_micros as f64
        })
        .collect();
    let main_in_window = in_window
        .iter()
        .filter(|r| r.get("_main") == Some(&serde_json::Value::Bool(true)))
        .count();
    let passed_in_window = in_window
        .iter()
        .filter(|r| field_str(r, "final_validate_status") == Some("PASSED"))
        .count();
    let mut by_finish: Vec<&Record> = finished.iter().collect();
    by_finish.sort_by(|a, b| {
        finished_secs(a)
            .partial_cmp(&finished_secs(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let last_green_main = by_finish
        .iter()
        .rfind(|r| {
            r.get("_main") == Some(&serde_json::Value::Bool(true))
                && field_str(r, "final_validate_status") == Some("PASSED")
                && finished_secs(r) * 1_000_000.0 <= end_micros as f64
        })
        .map(|r| {
            (
                (finished_secs(r) * 1_000_000.0) as i64,
                run_target(r).unwrap_or("").to_owned(),
            )
        });
    // v1 integration: newest main-tip verdict carried over time.
    let mut events: Vec<&Record> = by_finish
        .iter()
        .filter(|r| r.get("_main") == Some(&serde_json::Value::Bool(true)))
        .copied()
        .collect();
    events.sort_by(|a, b| {
        finished_secs(a)
            .partial_cmp(&finished_secs(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let (mut green, mut red, mut unknown) = (0.0_f64, 0.0_f64, 0.0_f64);
    let mut cursor = start;
    let mut state: Option<bool> = events
        .iter()
        .rfind(|r| finished_secs(r) < start)
        .map(|r| field_str(r, "final_validate_status") == Some("PASSED"));
    for record in events
        .iter()
        .filter(|r| finished_secs(r) >= start && finished_secs(r) <= end)
    {
        let span = finished_secs(record) - cursor;
        match state {
            None => unknown += span,
            Some(true) => green += span,
            Some(false) => red += span,
        }
        cursor = finished_secs(record);
        state = Some(field_str(record, "final_validate_status") == Some("PASSED"));
    }
    match state {
        None => unknown += end - cursor,
        Some(true) => green += end - cursor,
        Some(false) => red += end - cursor,
    }
    let extra = load_classifications(config.classifications.as_deref())?;
    let commit_states = classify_commits(
        &history,
        &finished,
        &extra,
        &config.artifacts_dir,
        &config.matrix_prefix,
        &config.journal_dir_field,
        &config.journal_layout,
    );
    let v2 = measure_commit_state(&commit_states, start, end);
    if config.rule == Rule::CommitState {
        green = v2.green_hours * 3600.0;
        red = v2.red_hours * 3600.0;
        unknown = v2.unknown_hours * 3600.0;
    }
    let mut failed_runs: Vec<FailedRun> = Vec::new();
    let mut in_window_sorted: Vec<&Record> = in_window.clone();
    in_window_sorted.sort_by(|a, b| {
        finished_secs(a)
            .partial_cmp(&finished_secs(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for record in in_window_sorted {
        if field_str(record, "final_validate_status") == Some("PASSED") {
            continue;
        }
        failed_runs.push(FailedRun {
            finished_micros: (finished_secs(record) * 1_000_000.0) as i64,
            status: field_str(record, "final_validate_status").map(str::to_owned),
            target: run_target(record).unwrap_or("").chars().take(12).collect(),
            main_tip: record.get("_main") == Some(&serde_json::Value::Bool(true)),
            split: failed_node_split(
                record,
                &config.artifacts_dir,
                &config.matrix_prefix,
                &config.journal_dir_field,
                &config.journal_layout,
            ),
            run: field_str(record, "_run_name").unwrap_or("").to_owned(),
        });
    }
    Ok(MeasureResult {
        branch: line.branch.clone(),
        kind: line.kind.clone(),
        line: line.name.clone(),
        land_time_source: if config.push_records.is_some() {
            "push records where covered; committer-time estimates elsewhere".to_owned()
        } else {
            "committer-time estimates".to_owned()
        },
        green_hours: green / 3600.0,
        red_hours: red / 3600.0,
        unknown_hours: unknown / 3600.0,
        passed_in_window,
        failed_runs,
        incomplete_in_window: incomplete,
        no_verdict_in_window: no_verdict,
        unprofiled_no_verdict,
        finished_in_window: in_window.len(),
        main_finished_in_window: main_in_window,
        last_green_main,
        v2,
        rule: config.rule,
    })
}

/// The paste-ready block for one measured line. Floats render with
/// two decimals (one for window/ago hours), as the authority's do.
pub fn render(
    result: &MeasureResult,
    config: &GreenHoursConfig,
    start_micros: i64,
    end_micros: i64,
) -> String {
    let hours = (micros_to_secs(end_micros) - micros_to_secs(start_micros)) / 3600.0;
    let state_note = match result.rule {
        Rule::CommitState => {
            "state = classified state (GREEN/RED/FLAKY/UNKNOWN, neighbour-filled) of the main tip"
        }
        Rule::TipAtFinish => {
            "state = verdict of the newest full validation whose target was the main tip at its finished_at"
        }
    };
    let mut lines = vec![
        format!(
            "main-green-hours rule={} window={}..{} ({hours:.1} h), source={}/*.json \
             (kind={}, full validations) + {} origin/{} first-parent history; land_time={}",
            result.rule.as_str(),
            fmt_time(Some(start_micros)),
            fmt_time(Some(end_micros)),
            config.runs_dir.display(),
            result.kind,
            result.line,
            result.branch,
            result.land_time_source,
        ),
        format!(
            "green_hours={:.2} red_hours={:.2} unknown_hours={:.2} (of {hours:.1} h; {state_note})",
            result.green_hours, result.red_hours, result.unknown_hours
        ),
    ];
    if result.rule == Rule::CommitState {
        let v2 = &result.v2;
        lines.push(format!(
            "mild_red_hours={:.2} flaky_hours={:.2} longest_red_hours={:.2} \
             (red stretches count RED + MILD RED; mild red is still red) \
             current_streak: state={} for {:.2} h at window end",
            v2.mild_red_hours,
            v2.flaky_hours,
            v2.longest_red_hours,
            v2.current_state,
            v2.current_streak_hours
        ));
    }
    match &result.last_green_main {
        None => lines.push("time_since_last_green_main_validation=none recorded".to_owned()),
        Some((finished, target)) => {
            let ago = (end_micros - finished) as f64 / 3_600_000_000.0;
            lines.push(format!(
                "last_green_main_validation={} target={} ({ago:.1} h before window end)",
                fmt_time(Some(*finished)),
                target.chars().take(12).collect::<String>()
            ));
        }
    }
    lines.push(format!(
        "full_validations_finished_in_window: passed={} failed={} \
         incomplete_started_in_window={} no_verdict_finished_in_window={} \
         unprofiled_no_verdict_excluded={} total_finished={} (of which main-tip: {})",
        result.passed_in_window,
        result.failed_runs.len(),
        result.incomplete_in_window,
        result.no_verdict_in_window,
        result.unprofiled_no_verdict,
        result.finished_in_window,
        result.main_finished_in_window,
    ));
    for item in &result.failed_runs {
        let split = match item.split {
            None => "failed_nodes=unknown (no DAG journal)".to_owned(),
            Some((matrix, other, _steps)) => {
                format!("failed_nodes: e2e_cell_matrix={matrix} other={other}")
            }
        };
        lines.push(format!(
            "failed {} target={} main_tip={} {} run={}",
            fmt_time(Some(item.finished_micros)),
            item.target,
            if item.main_tip { "yes" } else { "no" },
            split,
            item.run
        ));
    }
    lines.join("\n")
}

/// Append the typed daily aggregate for the primary line to the
/// configured spool (one JSONL record). Emission failures are
/// swallowed by the caller contract: stdout already happened.
pub fn append_daily_aggregate(
    spool: &Path,
    team: &str,
    result: &MeasureResult,
    end_micros: i64,
) -> std::io::Result<()> {
    let date = {
        let text = fmt_time(Some(end_micros));
        text[..10].to_owned()
    };
    let emitted = {
        let secs = end_micros.div_euclid(1_000_000);
        let tod = secs.rem_euclid(86_400);
        format!(
            "{}T{:02}:{:02}:{:02}Z",
            date,
            tod / 3600,
            (tod % 3600) / 60,
            tod % 60
        )
    };
    let denom =
        result.green_hours + result.red_hours + result.v2.mild_red_hours + result.v2.flaky_hours;
    let record = serde_json::json!({
        "kind": "daily_aggregate",
        "event_id": format!("daily-{date}-{team}"),
        "emitted_at": emitted,
        "team": team,
        "host": "",
        "run_id": format!("daily-{date}"),
        "producer": "main-green-hours",
        "legacy": {},
        "fields": {
            "branch": result.branch,
            "green_hours": result.green_hours,
            "red_hours": result.red_hours,
            "mild_red_hours": result.v2.mild_red_hours,
            "flaky_hours": result.v2.flaky_hours,
            "unknown_hours": result.unknown_hours,
            "flaky_rate": if denom != 0.0 { result.v2.flaky_hours / denom } else { 0.0 },
        },
    });
    let mut line = serde_json::to_string(&record).map_err(std::io::Error::other)?;
    line.push('\n');
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(spool)?;
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(pairs: Vec<(&str, serde_json::Value)>) -> Record {
        pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
    }

    fn history3() -> Vec<(f64, String)> {
        vec![
            (0.0, "a".repeat(40)),
            (21_600.0, "b".repeat(40)),
            (43_200.0, "c".repeat(40)),
        ]
    }

    #[test]
    fn commit_state_classifies_and_fills() {
        // PASSED on a, FAILED (no journal -> RED) on c: b disagrees
        // with both neighbours and stays UNKNOWN.
        let dir = Path::new("/nonexistent-artifacts");
        let passed = rec(vec![
            ("target", serde_json::json!("a".repeat(40))),
            ("final_validate_status", serde_json::json!("PASSED")),
        ]);
        let failed = rec(vec![
            ("target", serde_json::json!("c".repeat(40))),
            ("final_validate_status", serde_json::json!("FAILED")),
        ]);
        let states = classify_commits(
            &history3(),
            &[passed, failed],
            &BTreeMap::new(),
            dir,
            "e2e.",
            "log_dir",
            "{run}",
        );
        let verdicts: Vec<&str> = states.iter().map(|s| s.verdict.as_str()).collect();
        assert_eq!(verdicts, vec!["GREEN", "UNKNOWN", "RED"]);
        let m = measure_commit_state(&states, 0.0, 72_000.0);
        assert!((m.green_hours - 6.0).abs() < 1e-9, "{m:?}");
        assert!((m.unknown_hours - 6.0).abs() < 1e-9, "{m:?}");
        assert!((m.red_hours - 8.0).abs() < 1e-9, "{m:?}");
        assert_eq!(m.current_state, "RED");
    }

    #[test]
    fn flaky_and_extra_fill() {
        let dir = Path::new("/nonexistent-artifacts");
        let a = "a".repeat(40);
        let pass = rec(vec![
            ("target", serde_json::json!(a.clone())),
            ("final_validate_status", serde_json::json!("PASSED")),
        ]);
        let fail = rec(vec![
            ("target", serde_json::json!(a.clone())),
            ("final_validate_status", serde_json::json!("FAILED")),
        ]);
        let mut extra = BTreeMap::new();
        extra.insert("b".repeat(40), ("RED".to_owned(), "bisect".to_owned()));
        // Extra rows never override a full validation (a stays FLAKY).
        extra.insert(a, ("GREEN".to_owned(), "bisect".to_owned()));
        let states = classify_commits(
            &history3(),
            &[pass, fail],
            &extra,
            dir,
            "e2e.",
            "log_dir",
            "{run}",
        );
        assert_eq!(states[0].verdict, "FLAKY");
        assert_eq!(states[1].verdict, "RED");
        assert_eq!(states[1].source, "bisect");
        assert_eq!(states[2].verdict, "UNKNOWN");
    }

    #[test]
    fn same_timestamp_stack_uses_newest_commit() {
        let states = vec![
            CommitState {
                sha: "a".into(),
                land_ts: 100.0,
                verdict: "RED".into(),
                source: "x".into(),
            },
            CommitState {
                sha: "b".into(),
                land_ts: 100.0,
                verdict: "GREEN".into(),
                source: "x".into(),
            },
        ];
        let m = measure_commit_state(&states, 0.0, 7_300.0);
        assert_eq!(m.current_state, "GREEN");
        assert!((m.green_hours - 2.0).abs() < 0.01, "{m:?}");
        assert!((m.red_hours).abs() < 1e-9, "{m:?}");
    }

    #[test]
    fn push_times_clamp_and_refuse_contradiction() {
        let history = vec![
            (0.0, "a".repeat(40)),
            (50_000.0, "b".repeat(40)),
            (40_000.0, "c".repeat(40)),
        ];
        let stamped = apply_push_times(&history, &[], "main").expect("no pushes clamp fine");
        assert!(stamped.windows(2).all(|w| w[0].0 <= w[1].0));
        let bad = vec![
            {
                let mut row = Record::new();
                row.insert("before".into(), serde_json::json!("b".repeat(40)));
                row.insert("after".into(), serde_json::json!("c".repeat(40)));
                row.insert(
                    "timestamp".into(),
                    serde_json::json!("1970-01-01T00:00:01Z"),
                );
                row
            },
            {
                let mut row = Record::new();
                row.insert("before".into(), serde_json::json!("a".repeat(40)));
                row.insert("after".into(), serde_json::json!("b".repeat(40)));
                row.insert(
                    "timestamp".into(),
                    serde_json::json!("1970-01-01T00:00:09Z"),
                );
                row
            },
        ];
        assert!(apply_push_times(&history, &bad, "main").is_err());
    }

    #[test]
    fn parse_time_naive_is_utc() {
        assert_eq!(
            parse_time_micros(Some("1970-01-01T01:00:00")),
            Some(3_600_000_000)
        );
        assert_eq!(
            parse_time_micros(Some("1970-01-01T01:00:00+01:00")),
            Some(0)
        );
        assert_eq!(parse_time_micros(None), None);
        assert_eq!(parse_time_micros(Some("junk")), None);
    }
}
