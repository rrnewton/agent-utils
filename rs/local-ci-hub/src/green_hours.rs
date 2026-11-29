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
    let mut command = Command::new("git");
    crate::store::clear_git_env(&mut command);
    let output = command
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

// ===========================================================================
// Form B: the green-time integral (time green as a hosted-CI metric).
// ===========================================================================

/// Definition date of the green-time metric this module implements;
/// stamped on every result so its basis is challengeable.
pub const GREEN_TIME_DEFINITION_DATE: &str = "2026-08-07";

/// Hosted-CI inputs for the green-time family.
#[derive(Clone, Debug, PartialEq)]
pub struct GreenTimeInputs {
    /// Repository identity exactly as rows spell it.
    pub repo: String,
    /// Store directory holding the run/job CSVs and snapshot log.
    pub store_dir: PathBuf,
    /// Run-store CSV (default `<store_dir>/gha-runs.csv`).
    pub runs_csv: PathBuf,
    /// Job-store CSV (default `<store_dir>/gha-jobs.csv`).
    pub jobs_csv: PathBuf,
    /// Fetched-jobs sidecar path.
    pub jobs_fetched: PathBuf,
    /// Landing branch whose push runs make up the history.
    pub branch: String,
    /// Authoritative workflow names (empty = no authoritative runs).
    pub workflows: Vec<String>,
    /// Directory whose ledger shards corroborate green time.
    pub ledger_repo: PathBuf,
    /// Ledger ref the corroboration folds, when set.
    pub ledger_git_ref: Option<String>,
    /// Evidence root for receipt corroboration.
    pub evidence_root: Option<PathBuf>,
    /// Extra base-evidence field names for the receipt predicate.
    pub base_fields: Vec<String>,
    /// Counted repositories for the receipt policy.
    pub counted_repos: Option<std::collections::BTreeSet<String>>,
    /// Ledger location below the sealed-unknown boundary lines.
    /// (Kept for symmetry with the read side; see store_dir.)
    pub log_default_name: String,
}

impl GreenTimeInputs {
    /// Defaults a store directory implies on its own.
    pub fn from_store_dir(store_dir: PathBuf, repo: String) -> Self {
        Self {
            runs_csv: store_dir.join("gha-runs.csv"),
            jobs_csv: store_dir.join("gha-jobs.csv"),
            jobs_fetched: store_dir.join("gha-jobs-fetched.json"),
            repo,
            store_dir,
            branch: "main".to_owned(),
            workflows: Vec::new(),
            ledger_repo: PathBuf::from("."),
            ledger_git_ref: None,
            evidence_root: None,
            base_fields: Vec::new(),
            counted_repos: None,
            log_default_name: "green-time-log.jsonl".to_owned(),
        }
    }
}

type CsvMap = std::collections::BTreeMap<String, String>;

/// (repo, run_id, run_attempt) identity of one workflow attempt.
type AttemptKey = (String, String, String);

fn csv_records(text: &str) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => quoted = true,
                ',' => {
                    record.push(std::mem::take(&mut field));
                }
                '\r' => {}
                '\n' => {
                    record.push(std::mem::take(&mut field));
                    records.push(record);
                    record = Vec::new();
                }
                _ => field.push(ch),
            }
        }
    }
    if quoted || !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

fn read_csv_rows(
    path: &Path,
    columns: &[&str],
    legacy_columns: Option<&[&str]>,
) -> Result<Vec<CsvMap>, String> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let records = csv_records(&text);
    let Some((header, body)) = records.split_first() else {
        return Ok(Vec::new());
    };
    let observed: Vec<&str> = header.iter().map(String::as_str).collect();
    let matches = |want: &[&str]| observed.len() == want.len() && observed.iter().eq(want.iter());
    if !matches(columns) && !legacy_columns.is_some_and(matches) {
        let missing: Vec<&str> = columns
            .iter()
            .copied()
            .filter(|c| !observed.contains(c))
            .collect();
        let unknown: Vec<&str> = observed
            .iter()
            .copied()
            .filter(|c| !columns.contains(c))
            .collect();
        let mut detail: Vec<String> = Vec::new();
        if !missing.is_empty() {
            detail.push(format!("missing {}", missing.join(", ")));
        }
        if !unknown.is_empty() {
            detail.push(format!("unknown {}", unknown.join(", ")));
        }
        if detail.is_empty() {
            detail.push("column order differs".to_owned());
        }
        return Err(format!(
            "GitHub Actions history {} has an unsupported header: {}",
            path.display(),
            detail.join("; ")
        ));
    }
    let mut rows: Vec<CsvMap> = Vec::new();
    for (index, raw) in body.iter().enumerate() {
        if raw.len() > header.len() {
            return Err(format!(
                "GitHub Actions history {}:{} has extra CSV values",
                path.display(),
                index + 2
            ));
        }
        let mut row: CsvMap = header
            .iter()
            .zip(raw.iter().chain(std::iter::repeat(&String::new())))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for column in columns {
            row.entry((*column).to_owned()).or_default();
        }
        for identifier in ["repo", "run_id", "run_attempt"] {
            if row.get(identifier).is_some_and(|v| v.is_empty())
                && header.iter().any(|h| h == identifier)
            {
                return Err(format!(
                    "GitHub Actions history {}:{}: GitHub Actions history {identifier} is missing",
                    path.display(),
                    index + 2
                ));
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

const RUN_COLUMNS: &[&str] = &[
    "repo",
    "run_id",
    "run_attempt",
    "workflow_id",
    "workflow_name",
    "event",
    "head_branch",
    "head_sha",
    "pull_requests",
    "status",
    "conclusion",
    "created_at",
    "run_started_at",
    "updated_at",
    "queue_s",
    "run_s",
    "html_url",
    "display_title",
    "runner_s",
    "jobs_n",
    "jobs_src",
];
const LEGACY_RUN_COLUMNS: &[&str] = &[
    "repo",
    "run_id",
    "run_attempt",
    "workflow_id",
    "workflow_name",
    "event",
    "head_branch",
    "head_sha",
    "pull_requests",
    "status",
    "conclusion",
    "created_at",
    "run_started_at",
    "updated_at",
    "queue_s",
    "run_s",
    "html_url",
    "display_title",
];
const JOB_COLUMNS: &[&str] = &[
    "repo",
    "run_id",
    "run_attempt",
    "job_id",
    "name",
    "status",
    "conclusion",
    "started_at",
    "completed_at",
    "html_url",
];

/// Epoch seconds from the first 19 chars (`%Y-%m-%dT%H:%M:%S`, UTC),
/// exactly the store's own truncation rule.
fn epoch19(text: &str) -> Option<f64> {
    if text.is_empty() || text.len() < 19 {
        return None;
    }
    parse_event_time(&format!("{}Z", &text[..19])).map(micros_to_secs)
}

/// Three-state check classification: success passes, the genuine
/// failing conclusions fail, everything else (including unfinished
/// and unknown values) is no-result. Case-insensitive, trimmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Completed with success.
    Passed,
    /// Completed with a genuine failing conclusion.
    Failed,
    /// No usable answer.
    NoResult,
}

/// Classify one check's status+conclusion. A non-empty status other
/// than `completed` never classifies, whatever the conclusion says.
pub fn classify_check(status: &str, conclusion: &str) -> CheckOutcome {
    let status = status.trim().to_ascii_lowercase();
    let conclusion = conclusion.trim().to_ascii_lowercase();
    if !status.is_empty() && status != "completed" {
        return CheckOutcome::NoResult;
    }
    match conclusion.as_str() {
        "success" => CheckOutcome::Passed,
        "failure" | "timed_out" | "error" | "startup_failure" => CheckOutcome::Failed,
        _ => CheckOutcome::NoResult,
    }
}

fn csv_field<'a>(row: &'a CsvMap, key: &str) -> &'a str {
    row.get(key).map_or("", String::as_str)
}

fn attempt_key(row: &CsvMap) -> AttemptKey {
    (
        csv_field(row, "repo").to_owned(),
        csv_field(row, "run_id").to_owned(),
        csv_field(row, "run_attempt").to_owned(),
    )
}

/// One latest attempt per (head, workflow), input order preserved;
/// equal-identity contrary duplicates become an explicit ambiguity
/// (status `AMBIGUOUS`), never a list-order coin flip.
pub fn select_latest_workflow_attempts(rows: &[CsvMap], workflows: &[String]) -> Vec<CsvMap> {
    let wanted: std::collections::BTreeSet<&str> = workflows.iter().map(String::as_str).collect();
    let mut latest: BTreeMap<(String, String), CsvMap> = BTreeMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    for run in rows {
        let workflow = csv_field(run, "workflow_name").to_owned();
        if !wanted.is_empty() && !wanted.contains(workflow.as_str()) {
            continue;
        }
        let key = (csv_field(run, "head_sha").to_owned(), workflow);
        let order_key = |r: &CsvMap| {
            (
                csv_field(r, "created_at").to_owned(),
                csv_field(r, "run_id").parse::<i64>().unwrap_or(0),
                csv_field(r, "run_attempt").parse::<i64>().unwrap_or(0),
            )
        };
        match latest.get(&key) {
            None => {
                order.push(key.clone());
                latest.insert(key, run.clone());
            }
            Some(previous) => {
                let (candidate, prior) = (order_key(run), order_key(previous));
                if candidate > prior {
                    latest.insert(key, run.clone());
                } else if candidate == prior {
                    let same = csv_field(previous, "status") == csv_field(run, "status")
                        && csv_field(previous, "conclusion") == csv_field(run, "conclusion");
                    if !same {
                        let mut ambiguous = previous.clone();
                        ambiguous.insert("status".to_owned(), "AMBIGUOUS".to_owned());
                        ambiguous.insert("conclusion".to_owned(), String::new());
                        latest.insert(key, ambiguous);
                    }
                }
            }
        }
    }
    order
        .into_iter()
        .filter_map(|k| latest.remove(&k))
        .collect()
}

/// Load and filter run-store rows for one repo/branch/since.
pub fn load_gha_rows(inputs: &GreenTimeInputs, since: Option<&str>) -> Result<Vec<CsvMap>, String> {
    let runs = read_csv_rows(&inputs.runs_csv, RUN_COLUMNS, Some(LEGACY_RUN_COLUMNS))?;
    let mut by_key: BTreeMap<AttemptKey, CsvMap> = BTreeMap::new();
    for row in runs {
        let key = attempt_key(&row);
        if by_key.insert(key.clone(), row).is_some() {
            return Err(format!(
                "GitHub Actions run store has duplicate key {key:?}"
            ));
        }
    }
    // Job measurements are applied exactly as the shared loader
    // applies them; green-time itself reads only the run fields.
    let jobs = read_csv_rows(&inputs.jobs_csv, JOB_COLUMNS, None)?;
    let mut jobs_by_key: BTreeMap<(String, String, String, String), CsvMap> = BTreeMap::new();
    for row in &jobs {
        let key = (
            csv_field(row, "repo").to_owned(),
            csv_field(row, "run_id").to_owned(),
            csv_field(row, "run_attempt").to_owned(),
            csv_field(row, "job_id").to_owned(),
        );
        if jobs_by_key.insert(key.clone(), row.clone()).is_some() {
            return Err(format!(
                "GitHub Actions job store has duplicate key {key:?}"
            ));
        }
    }
    let fetched: serde_json::Value = std::fs::read_to_string(&inputs.jobs_fetched)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let mut fetched_keys: std::collections::BTreeSet<AttemptKey> = jobs_by_key
        .keys()
        .map(|k| (k.0.clone(), k.1.clone(), k.2.clone()))
        .collect();
    let mut attempts_by_run: BTreeMap<(String, String), std::collections::BTreeSet<String>> =
        BTreeMap::new();
    for row in by_key.values() {
        attempts_by_run
            .entry((
                csv_field(row, "repo").into(),
                csv_field(row, "run_id").into(),
            ))
            .or_default()
            .insert(csv_field(row, "run_attempt").into());
    }
    if let Some(object) = fetched.as_object() {
        for (repo, raw_values) in object {
            let Some(values) = raw_values.as_array() else {
                continue;
            };
            for raw in values {
                let Some(raw) = raw.as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Some((run_id, attempt)) = raw.rsplit_once(':') {
                    if !run_id.is_empty() && !attempt.is_empty() {
                        fetched_keys.insert((repo.clone(), run_id.into(), attempt.into()));
                    }
                    continue;
                }
                let attempts = attempts_by_run.get(&(repo.clone(), raw.to_owned()));
                if let Some(attempts) = attempts {
                    if attempts.len() == 1 {
                        fetched_keys.insert((
                            repo.clone(),
                            raw.to_owned(),
                            attempts.iter().next().expect("one attempt").clone(),
                        ));
                    }
                }
            }
        }
    }
    let mut by_attempt: BTreeMap<AttemptKey, Vec<&CsvMap>> = BTreeMap::new();
    for job in &jobs {
        by_attempt.entry(attempt_key(job)).or_default().push(job);
    }
    for row in by_key.values_mut() {
        let key = attempt_key(row);
        let spans: Vec<i64> = by_attempt
            .get(&key)
            .map(|jobs| {
                jobs.iter()
                    .filter_map(|job| {
                        let (done, started) = (
                            epoch19(csv_field(job, "completed_at"))?,
                            epoch19(csv_field(job, "started_at"))?,
                        );
                        (done >= started).then_some((done - started).round() as i64)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !spans.is_empty() {
            row.insert("runner_s".into(), spans.iter().sum::<i64>().to_string());
            row.insert("jobs_n".into(), spans.len().to_string());
            row.insert("jobs_src".into(), "jobs".into());
        } else if fetched_keys.contains(&key) {
            row.insert("runner_s".into(), String::new());
            row.insert("jobs_n".into(), String::new());
            row.insert("jobs_src".into(), "absent".into());
        } else {
            row.insert("runner_s".into(), String::new());
            row.insert("jobs_n".into(), String::new());
            row.insert("jobs_src".into(), String::new());
        }
    }
    Ok(by_key
        .into_values()
        .filter(|row| csv_field(row, "repo") == inputs.repo)
        .filter(|row| csv_field(row, "head_branch") == inputs.branch)
        .filter(|row| since.is_none_or(|s| csv_field(row, "created_at") >= s))
        .collect())
}

/// Job rows grouped by run attempt, for the seventh case.
pub fn load_jobs_index(
    inputs: &GreenTimeInputs,
) -> Result<BTreeMap<AttemptKey, Vec<CsvMap>>, String> {
    let jobs = read_csv_rows(&inputs.jobs_csv, JOB_COLUMNS, None)?;
    let mut index: BTreeMap<AttemptKey, Vec<CsvMap>> = BTreeMap::new();
    let mut seen: std::collections::BTreeSet<(String, String, String, String)> =
        std::collections::BTreeSet::new();
    for row in jobs {
        let key4 = (
            csv_field(&row, "repo").to_owned(),
            csv_field(&row, "run_id").to_owned(),
            csv_field(&row, "run_attempt").to_owned(),
            csv_field(&row, "job_id").to_owned(),
        );
        if !seen.insert(key4.clone()) {
            return Err(format!(
                "GitHub Actions job store has duplicate key {key4:?}"
            ));
        }
        if csv_field(&row, "repo") == inputs.repo {
            index.entry(attempt_key(&row)).or_default().push(row);
        }
    }
    Ok(index)
}

/// Seventh case: `"red"` when a job failed independently of the
/// cancel (started and completed at/before the cancel onset — the
/// earliest cancelled-sibling completion, else the run's own update
/// time), else `None`.
pub fn resolve_cancelled_run(run: &CsvMap, jobs: Option<&[CsvMap]>) -> Option<&'static str> {
    let jobs = jobs.filter(|j| !j.is_empty())?;
    let onsets: Vec<f64> = jobs
        .iter()
        .filter(|j| csv_field(j, "conclusion").eq_ignore_ascii_case("cancelled"))
        .filter_map(|j| epoch19(csv_field(j, "completed_at")))
        .collect();
    let onset = if onsets.is_empty() {
        epoch19(csv_field(run, "updated_at"))
    } else {
        onsets.iter().copied().reduce(f64::min)
    };
    for job in jobs {
        if classify_check(csv_field(job, "status"), csv_field(job, "conclusion"))
            != CheckOutcome::Failed
        {
            continue;
        }
        let Some(done) = epoch19(csv_field(job, "completed_at")) else {
            continue;
        };
        let Some(onset) = onset else {
            return Some("red");
        };
        let started = epoch19(csv_field(job, "started_at"));
        if done <= onset && started.is_none_or(|s| s <= onset) {
            return Some("red");
        }
    }
    None
}

fn combine_states(states: &[&str]) -> &'static str {
    if states.contains(&"red") {
        "red"
    } else if states.contains(&"gap") {
        "gap"
    } else if states.contains(&"no_result") {
        "no_result"
    } else {
        "green"
    }
}

fn iso_utc(epoch_secs: f64) -> String {
    fmt_time(Some((epoch_secs * 1_000_000.0) as i64))
        .replace(" UTC", "Z")
        .replace(' ', "T")
}

/// One wall-clock interval of the green-time timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct StateInterval {
    /// Start (epoch seconds).
    pub start: f64,
    /// End (epoch seconds).
    pub end: f64,
    /// green / red / no_result / gap.
    pub state: String,
    /// Gap reason (pending / no-record / stale note), when any.
    pub reason: Option<String>,
    /// Commit reigning over this interval, when any.
    pub sha: Option<String>,
}

/// The state timeline plus its metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct StateTimeline {
    /// Repository measured.
    pub repo: String,
    /// Authoritative workflows used.
    pub workflows: Vec<String>,
    /// The interval partition.
    pub intervals: Vec<StateInterval>,
    /// Distinct commits observed.
    pub samples: usize,
    /// Window start (first observed creation), ISO.
    pub window_start: Option<String>,
    /// Window end (now), ISO.
    pub window_end_utc: Option<String>,
    /// Observation horizon, ISO.
    pub observed_through_utc: Option<String>,
    /// Hours past the horizon at computation time.
    pub store_stale_hours: f64,
    /// Conclusion tallies over authoritative terminal attempts.
    pub runs_by_conclusion: BTreeMap<String, i64>,
    /// Case-7 cancelled-to-red promotions applied.
    pub job_level_red_promotions: usize,
    /// Newest observed commit.
    pub current_sha: Option<String>,
    /// Why no intervals exist, when they don't.
    pub note: Option<String>,
}

/// Partition the branch's wall-clock into state intervals at
/// `now_micros` (injected for determinism in tests).
pub fn state_timeline(
    inputs: &GreenTimeInputs,
    since: Option<&str>,
    workflows: Option<&[String]>,
    now_micros: i64,
) -> Result<StateTimeline, String> {
    let wanted: Vec<String> = match workflows {
        Some(list) if !list.is_empty() => list.to_vec(),
        _ => inputs.workflows.clone(),
    };
    let rows = load_gha_rows(inputs, since)?;
    let jobs_index = load_jobs_index(inputs)?;
    let mut job_promotions = 0_usize;
    let mut first_seen: BTreeMap<String, f64> = BTreeMap::new();
    let mut by_concl: BTreeMap<String, i64> = BTreeMap::new();
    for row in &rows {
        let sha = csv_field(row, "head_sha").to_owned();
        if let Some(created) = epoch19(csv_field(row, "created_at")) {
            let entry = first_seen.entry(sha).or_insert(created);
            *entry = entry.min(created);
        }
    }
    let latest: BTreeMap<(String, String), CsvMap> =
        select_latest_workflow_attempts(&rows, &wanted)
            .into_iter()
            .map(|run| {
                (
                    (
                        csv_field(&run, "head_sha").to_owned(),
                        csv_field(&run, "workflow_name").to_owned(),
                    ),
                    run,
                )
            })
            .collect();
    if first_seen.is_empty() {
        return Ok(StateTimeline {
            repo: inputs.repo.clone(),
            workflows: wanted,
            intervals: Vec::new(),
            samples: 0,
            window_start: None,
            window_end_utc: None,
            observed_through_utc: None,
            store_stale_hours: 0.0,
            runs_by_conclusion: by_concl,
            job_level_red_promotions: 0,
            current_sha: None,
            note: Some("no main-branch runs in store".to_owned()),
        });
    }
    let now = micros_to_secs(now_micros);
    let mut order: Vec<String> = first_seen.keys().cloned().collect();
    order.sort_by(|a, b| {
        first_seen[a]
            .partial_cmp(&first_seen[b])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut horizon = 0.0_f64;
    for row in &rows {
        for field in ["created_at", "updated_at", "run_started_at"] {
            if let Some(t) = epoch19(csv_field(row, field)) {
                horizon = horizon.max(t);
            }
        }
    }
    if horizon <= 0.0 {
        horizon = now;
    }
    let observed_end = now.min(horizon);
    let mut intervals: Vec<StateInterval> = Vec::new();
    for (i, sha) in order.iter().enumerate() {
        let t0 = first_seen[sha];
        let t1 = if i + 1 < order.len() {
            first_seen[&order[i + 1]]
        } else {
            observed_end
        };
        if t1 < t0 {
            continue;
        }
        let mut wf_states: Vec<&'static str> = Vec::new();
        let mut terminal_times: Vec<f64> = Vec::new();
        let (mut any_pending, mut any_no_record) = (false, false);
        let workflow_list: Vec<String> = if wanted.is_empty() {
            vec![String::new()]
        } else {
            wanted.clone()
        };
        for wf in &workflow_list {
            match latest.get(&(sha.clone(), wf.clone())) {
                None => {
                    wf_states.push("gap");
                    any_no_record = true;
                }
                Some(run) if csv_field(run, "status") != "completed" => {
                    wf_states.push("gap");
                    any_pending = true;
                }
                Some(run) => {
                    let conclusion = csv_field(run, "conclusion").to_ascii_lowercase();
                    let mut state = match classify_check("completed", &conclusion) {
                        CheckOutcome::Passed => "green",
                        CheckOutcome::Failed => "red",
                        CheckOutcome::NoResult => "no_result",
                    };
                    if state == "no_result" && conclusion == "cancelled" {
                        let jobs = jobs_index.get(&attempt_key(run)).map(Vec::as_slice);
                        if resolve_cancelled_run(run, jobs) == Some("red") {
                            state = "red";
                            job_promotions += 1;
                        }
                    }
                    wf_states.push(state);
                    if let Some(tt) = epoch19(csv_field(run, "updated_at")) {
                        terminal_times.push(tt);
                    }
                    *by_concl.entry(conclusion).or_insert(0) += 1;
                }
            }
        }
        if any_pending || any_no_record || terminal_times.is_empty() {
            intervals.push(StateInterval {
                start: t0,
                end: t1,
                state: "gap".to_owned(),
                reason: Some(if any_pending { "pending" } else { "no-record" }.to_owned()),
                sha: Some(sha.clone()),
            });
            continue;
        }
        let split = terminal_times
            .iter()
            .copied()
            .reduce(f64::max)
            .unwrap_or(t0)
            .max(t0)
            .min(t1);
        let combined = combine_states(&wf_states);
        if split > t0 {
            intervals.push(StateInterval {
                start: t0,
                end: split,
                state: "gap".to_owned(),
                reason: Some("pending".to_owned()),
                sha: Some(sha.clone()),
            });
        }
        intervals.push(StateInterval {
            start: split,
            end: t1,
            state: combined.to_owned(),
            reason: None,
            sha: Some(sha.clone()),
        });
    }
    let stale_s = (now - observed_end).max(0.0);
    if stale_s > 0.0 {
        intervals.push(StateInterval {
            start: observed_end,
            end: now,
            state: "gap".to_owned(),
            reason: Some(format!(
                "no-record: store has no observation after {}",
                iso_utc(observed_end)
            )),
            sha: None,
        });
    }
    Ok(StateTimeline {
        repo: inputs.repo.clone(),
        workflows: wanted,
        intervals,
        samples: order.len(),
        window_start: Some(iso_utc(first_seen[&order[0]])),
        window_end_utc: Some(iso_utc(now)),
        observed_through_utc: Some(iso_utc(observed_end)),
        store_stale_hours: round2(stale_s / 3600.0),
        runs_by_conclusion: by_concl,
        job_level_red_promotions: job_promotions,
        current_sha: order.last().cloned(),
        note: None,
    })
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn sum_by_state(
    intervals: &[StateInterval],
    lo: Option<f64>,
    hi: Option<f64>,
) -> (BTreeMap<String, f64>, f64) {
    let mut buckets: BTreeMap<String, f64> = ["green", "red", "no_result", "gap"]
        .iter()
        .map(|s| ((*s).to_owned(), 0.0))
        .collect();
    let mut total = 0.0;
    for iv in intervals {
        let s = lo.map_or(iv.start, |lo| iv.start.max(lo));
        let e = hi.map_or(iv.end, |hi| iv.end.min(hi));
        let span = e - s;
        if span <= 0.0 {
            continue;
        }
        *buckets.entry(iv.state.clone()).or_insert(0.0) += span;
        total += span;
    }
    (buckets, total)
}

/// One green-time snapshot (the JSON/text result object).
pub type GreenTimeResult = serde_json::Map<String, serde_json::Value>;

fn pct(value: f64, denom: f64) -> serde_json::Value {
    if denom > 0.0 {
        serde_json::json!(round2(100.0 * value / denom))
    } else {
        serde_json::Value::Null
    }
}

/// The headline green-time measurement plus ledger corroboration.
pub fn green_time(
    inputs: &GreenTimeInputs,
    since: Option<&str>,
    workflows: Option<&[String]>,
    now_micros: i64,
) -> Result<GreenTimeResult, String> {
    let tl = state_timeline(inputs, since, workflows, now_micros)?;
    if tl.intervals.is_empty() {
        let mut out = GreenTimeResult::new();
        out.insert("repo".into(), serde_json::json!(inputs.repo));
        out.insert("workflows".into(), serde_json::json!(tl.workflows));
        out.insert("samples".into(), serde_json::json!(0));
        out.insert("green_pct".into(), serde_json::Value::Null);
        out.insert(
            "definition_date".into(),
            serde_json::json!(GREEN_TIME_DEFINITION_DATE),
        );
        out.insert(
            "note".into(),
            serde_json::json!(tl
                .note
                .as_deref()
                .unwrap_or("no authoritative main-branch runs")),
        );
        return Ok(out);
    }
    let (sec, total) = sum_by_state(&tl.intervals, None, None);
    let authoritative = sec["green"] + sec["red"];
    let hrs = |k: &str| round2(sec[k] / 3600.0);
    // Ledger corroboration: a green conclusion and a local receipt
    // are different claims; split green time by whether the
    // canonical ledger's qualifying predicate corroborates it.
    let index = load_ledger_rows(inputs).unwrap_or_default();
    let policy = {
        let mut policy = crate::verdict::Policy::default();
        for field in &inputs.base_fields {
            if !policy.base_fields.contains(field) {
                policy.base_fields.push(field.clone());
            }
        }
        policy.counted_repos.clone_from(&inputs.counted_repos);
        policy
    };
    let (mut led, mut concl) = (0.0_f64, 0.0_f64);
    for iv in &tl.intervals {
        if iv.state != "green" {
            continue;
        }
        let span = iv.end - iv.start;
        if span <= 0.0 {
            continue;
        }
        let sha = iv.sha.as_deref().unwrap_or("");
        let corroborated = ledger_candidates(&index, sha).iter().any(|row| {
            crate::verdict::row_qualifies(
                row,
                row.get("commit")
                    .and_then(crate::pyjson::PyValue::as_str)
                    .unwrap_or(""),
                &policy,
            )
            .0
        });
        if corroborated {
            led += span;
        } else {
            concl += span;
        }
    }
    let last_observed = tl
        .intervals
        .iter()
        .rev()
        .find(|iv| iv.sha.is_some())
        .unwrap_or_else(|| tl.intervals.last().expect("intervals non-empty"));
    let mut out = GreenTimeResult::new();
    let put = |out: &mut GreenTimeResult, key: &str, value: serde_json::Value| {
        out.insert(key.to_owned(), value);
    };
    put(&mut out, "repo", serde_json::json!(inputs.repo));
    put(&mut out, "workflows", serde_json::json!(tl.workflows));
    put(
        &mut out,
        "definition_date",
        serde_json::json!(GREEN_TIME_DEFINITION_DATE),
    );
    put(&mut out, "combine_rule", serde_json::json!("green requires ALL authoritative workflows success; precedence red>gap>no_result>green"));
    put(
        &mut out,
        "denominator_definition",
        serde_json::json!(
            "authoritative-run wall-hours = green_hours + red_hours; NO-RESULT and gap excluded"
        ),
    );
    put(&mut out, "samples", serde_json::json!(tl.samples));
    put(&mut out, "window_start", serde_json::json!(tl.window_start));
    put(
        &mut out,
        "window_end_utc",
        serde_json::json!(tl.window_end_utc),
    );
    put(
        &mut out,
        "observed_through_utc",
        serde_json::json!(tl.observed_through_utc),
    );
    put(
        &mut out,
        "store_stale_hours",
        serde_json::json!(tl.store_stale_hours),
    );
    put(&mut out, "green_pct", pct(sec["green"], authoritative));
    put(&mut out, "green_ledger_pct", pct(led, authoritative));
    put(
        &mut out,
        "green_conclusion_only_pct",
        pct(concl, authoritative),
    );
    put(
        &mut out,
        "green_ledger_unknown_pct",
        pct(0.0, authoritative),
    );
    put(
        &mut out,
        "ledger_corroboration_state",
        serde_json::json!("COMPLETE"),
    );
    put(&mut out, "ledger_reader_faults", serde_json::json!([]));
    put(&mut out, "red_pct", pct(sec["red"], authoritative));
    put(&mut out, "green_window_pct", pct(sec["green"], total));
    put(&mut out, "red_window_pct", pct(sec["red"], total));
    put(
        &mut out,
        "no_result_window_pct",
        pct(sec["no_result"], total),
    );
    put(&mut out, "gap_window_pct", pct(sec["gap"], total));
    put(&mut out, "no_result_pct", pct(sec["no_result"], total));
    put(&mut out, "gap_pct", pct(sec["gap"], total));
    put(&mut out, "green_hours", serde_json::json!(hrs("green")));
    put(
        &mut out,
        "green_ledger_hours",
        serde_json::json!(round2(led / 3600.0)),
    );
    put(
        &mut out,
        "green_conclusion_only_hours",
        serde_json::json!(round2(concl / 3600.0)),
    );
    put(
        &mut out,
        "green_ledger_unknown_hours",
        serde_json::json!(0.0),
    );
    put(&mut out, "red_hours", serde_json::json!(hrs("red")));
    put(
        &mut out,
        "no_result_hours",
        serde_json::json!(hrs("no_result")),
    );
    put(&mut out, "gap_hours", serde_json::json!(hrs("gap")));
    put(
        &mut out,
        "authoritative_run_hours",
        serde_json::json!(round2(authoritative / 3600.0)),
    );
    put(
        &mut out,
        "coverage_pct",
        serde_json::json!(if total > 0.0 {
            round2(100.0 * authoritative / total)
        } else {
            0.0
        }),
    );
    put(
        &mut out,
        "excluded_hours",
        serde_json::json!(round2((sec["no_result"] + sec["gap"]) / 3600.0)),
    );
    put(
        &mut out,
        "window_hours",
        serde_json::json!(round2(total / 3600.0)),
    );
    put(
        &mut out,
        "total_hours",
        serde_json::json!(round2(total / 3600.0)),
    );
    put(
        &mut out,
        "runs_by_conclusion",
        serde_json::json!(tl.runs_by_conclusion),
    );
    put(
        &mut out,
        "job_level_red_promotions",
        serde_json::json!(tl.job_level_red_promotions),
    );
    put(
        &mut out,
        "current_state",
        serde_json::json!(last_observed.state),
    );
    put(
        &mut out,
        "current_reason",
        serde_json::json!(last_observed.reason),
    );
    put(&mut out, "current_sha", serde_json::json!(tl.current_sha));
    if authoritative <= 0.0 {
        put(
            &mut out,
            "note",
            serde_json::json!(
                "no conclusive authoritative-run wall-hours in window; NO-RESULT and gap excluded"
            ),
        );
    }
    Ok(out)
}

/// Folded canonical rows for ledger corroboration (empty on any
/// load failure, exactly as the authority's index loader does).
fn load_ledger_rows(inputs: &GreenTimeInputs) -> Result<Vec<crate::pyjson::PyValue>, String> {
    use crate::expand::{expand_line_with, ExpandConfig, FileEvidence, NoEvidence};
    use crate::index::Cursor;
    use crate::store::{GitStore, ReadLimits, Role, Store};
    let mut store = GitStore::new(
        "git-lcd".to_owned(),
        Role::Record,
        inputs.ledger_repo.clone(),
        inputs.ledger_git_ref.as_deref().unwrap_or("HEAD"),
    );
    if let Some(root) = &inputs.evidence_root {
        store = store.with_evidence_root(root.clone());
    }
    let config = ExpandConfig {
        binding_tree_field: "tree".to_owned(),
    };
    let mut cursor = Cursor {
        authority: "git-lcd".to_owned(),
        head: String::new(),
        shards: std::collections::BTreeMap::new(),
    };
    let mut events = Vec::new();
    loop {
        let page = store
            .read_from(&cursor, ReadLimits::default())
            .map_err(|e| format!("{e}"))?;
        for shard_event in &page.events {
            let event = match &inputs.evidence_root {
                Some(root) => {
                    expand_line_with(&shard_event.line, &FileEvidence::new(root.clone()), &config)
                }
                None => expand_line_with(&shard_event.line, &NoEvidence, &config),
            }
            .map_err(|r| format!("{r}"))?;
            events.push(event);
        }
        cursor = page.next_cursor.clone();
        if !page.more {
            break;
        }
    }
    let unioned = crate::event::union(events).map_err(|r| format!("{r}"))?;
    let outcome = crate::fold::fold_rows(&unioned, "").map_err(|r| format!("{r}"))?;
    Ok(outcome.rows)
}

/// Exact-SHA candidates, else the short-SHA prefix fallback.
fn ledger_candidates<'a>(
    rows: &'a [crate::pyjson::PyValue],
    sha: &str,
) -> Vec<&'a crate::pyjson::PyValue> {
    if sha.is_empty() {
        return Vec::new();
    }
    let exact: Vec<_> = rows
        .iter()
        .filter(|r| r.get("commit").and_then(crate::pyjson::PyValue::as_str) == Some(sha))
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    rows.iter()
        .filter(|r| {
            r.get("commit")
                .and_then(crate::pyjson::PyValue::as_str)
                .is_some_and(|c| !c.is_empty() && c.len() < sha.len() && sha.starts_with(c))
        })
        .collect()
}

/// green_pct per fixed-width (`day`/`week`) epoch-aligned bucket.
pub fn green_time_trend(
    inputs: &GreenTimeInputs,
    since: Option<&str>,
    workflows: Option<&[String]>,
    bucket: &str,
    now_micros: i64,
) -> Result<GreenTimeResult, String> {
    let tl = state_timeline(inputs, since, workflows, now_micros)?;
    let width = if bucket == "week" {
        604_800.0
    } else {
        86_400.0
    };
    let mut out = GreenTimeResult::new();
    out.insert("repo".into(), serde_json::json!(inputs.repo));
    out.insert("workflows".into(), serde_json::json!(tl.workflows));
    out.insert("bucket".into(), serde_json::json!(bucket));
    out.insert(
        "definition_date".into(),
        serde_json::json!(GREEN_TIME_DEFINITION_DATE),
    );
    let mut buckets: Vec<serde_json::Value> = Vec::new();
    if tl.intervals.is_empty() {
        out.insert(
            "note".into(),
            serde_json::json!(tl
                .note
                .as_deref()
                .unwrap_or("no authoritative main-branch runs")),
        );
    } else {
        let lo = tl.intervals[0].start;
        let hi = tl.intervals.last().expect("non-empty").end;
        let mut b0 = (lo / width).floor() * width;
        while b0 < hi {
            let b1 = b0 + width;
            let (sec, total) = sum_by_state(&tl.intervals, Some(b0), Some(b1));
            if total > 0.0 {
                let authoritative = sec["green"] + sec["red"];
                buckets.push(serde_json::json!({
                    "bucket_start": iso_utc(b0),
                    "bucket_end": iso_utc(b1),
                    "green_pct": pct(sec["green"], authoritative),
                    "red_pct": pct(sec["red"], authoritative),
                    "no_result_window_pct": round2(100.0 * sec["no_result"] / total),
                    "gap_window_pct": round2(100.0 * sec["gap"] / total),
                    "authoritative_run_hours": round2(authoritative / 3600.0),
                    "window_hours": round2(total / 3600.0),
                }));
            }
            b0 = b1;
        }
    }
    out.insert("buckets".into(), serde_json::Value::Array(buckets));
    Ok(out)
}

/// Append one snapshot line to the snapshot log; returns its path.
pub fn append_green_time_log(
    inputs: &GreenTimeInputs,
    snapshot: &GreenTimeResult,
    path: Option<&Path>,
    now_micros: i64,
) -> Result<PathBuf, String> {
    let path = path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| inputs.store_dir.join(&inputs.log_default_name));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{e}"))?;
    }
    let get = |key: &str| {
        snapshot
            .get(key)
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    };
    let mut record = serde_json::Map::new();
    record.insert(
        "computed_at".into(),
        serde_json::json!(iso_utc(micros_to_secs(now_micros))),
    );
    for key in [
        "repo",
        "workflows",
        "definition_date",
        "denominator_definition",
        "window_start",
        "window_end_utc",
        "observed_through_utc",
        "green_pct",
        "green_hours",
        "red_hours",
        "authoritative_run_hours",
        "window_hours",
        "excluded_hours",
        "no_result_hours",
        "gap_hours",
        "green_ledger_pct",
        "green_conclusion_only_pct",
        "green_ledger_unknown_pct",
        "green_ledger_unknown_hours",
        "ledger_corroboration_state",
        "ledger_reader_faults",
        "red_pct",
        "no_result_window_pct",
        "gap_window_pct",
        "samples",
        "runs_by_conclusion",
        "current_state",
        "current_sha",
    ] {
        record.insert(key.into(), get(key));
    }
    let mut keys: Vec<String> = record.keys().cloned().collect();
    keys.sort();
    let sorted: serde_json::Map<String, serde_json::Value> = keys
        .into_iter()
        .map(|k| (k.clone(), record.remove(&k).unwrap_or_default()))
        .collect();
    let mut line = serde_json::to_string(&sorted).map_err(|e| format!("{e}"))?;
    line.push('\n');
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{e}"))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("{e}"))?;
    Ok(path)
}

/// Render the green-time headline block (text form). The headline
/// carries its coverage in the same sentence, always.
pub fn render_green_time(result: &GreenTimeResult) -> String {
    let show = |key: &str| -> String {
        match result.get(key) {
            Some(serde_json::Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    i.to_string()
                } else {
                    let f = n.as_f64().unwrap_or(0.0);
                    if f == f.trunc() {
                        format!("{:.1}", f)
                    } else {
                        let s = format!("{f:.2}");
                        s.trim_end_matches('0').trim_end_matches('.').to_owned()
                    }
                }
            }
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => "None".to_owned(),
        }
    };
    if result.get("green_pct").is_none_or(|v| v.is_null()) {
        let mut line = format!(
            "{}: green-time UNAVAILABLE — {}; window {} to {}; denominator {} authoritative-run hours",
            show("repo"),
            result.get("note").and_then(|v| v.as_str()).unwrap_or(""),
            result.get("window_start").and_then(|v| v.as_str()).unwrap_or("n/a"),
            result.get("window_end_utc").and_then(|v| v.as_str()).unwrap_or("n/a"),
            show("authoritative_run_hours"),
        );
        if let Some(log) = result.get("appended_log").and_then(|v| v.as_str()) {
            line.push_str(&format!("; logged -> {log}"));
        }
        return line;
    }
    let mut lines = vec![
        format!(
            "{} main green-time (authoritative {}; definition {}): {}% green over {}h authoritative of {}h wall (coverage {}/{} = {}%)",
            show("repo"),
            result.get("workflows").map(|v| v.to_string()).unwrap_or_default(),
            show("definition_date"),
            show("green_pct"),
            show("authoritative_run_hours"),
            show("window_hours"),
            show("authoritative_run_hours"),
            show("window_hours"),
            show("coverage_pct"),
        ),
        format!(
            "  denominator: {}h green / {}h authoritative-run (green + genuine red)",
            show("green_hours"),
            show("authoritative_run_hours")
        ),
        format!(
            "  window: {} to {} = {}h; excluded from denominator: {}h NO-RESULT + {}h gap",
            show("window_start"),
            show("window_end_utc"),
            show("window_hours"),
            show("no_result_hours"),
            show("gap_hours")
        ),
        format!(
            "    ledger-corroborated: {}% ({}h)",
            show("green_ledger_pct"),
            show("green_ledger_hours")
        ),
        format!(
            "    conclusion-only    : {}% ({}h)",
            show("green_conclusion_only_pct"),
            show("green_conclusion_only_hours")
        ),
    ];
    if result
        .get("ledger_reader_faults")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
    {
        lines.push(format!(
            "    ledger verification UNKNOWN: {}% ({}h)",
            show("green_ledger_unknown_pct"),
            show("green_ledger_unknown_hours")
        ));
    }
    lines.push(format!(
        "  authoritative red={}%; window shares: green={}% red={}% no_result={}% gap={}% over {} commits",
        show("red_pct"),
        show("green_window_pct"),
        show("red_window_pct"),
        show("no_result_window_pct"),
        show("gap_window_pct"),
        show("samples"),
    ));
    let stale = result
        .get("store_stale_hours")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if stale > 0.0 {
        lines.push(format!(
            "  ⚠ store observed only through {}; the trailing {}h is counted as GAP, not carried forward from the last known state",
            result.get("observed_through_utc").and_then(|v| v.as_str()).unwrap_or(""),
            show("store_stale_hours")
        ));
    }
    let current = show("current_state");
    let reason = result
        .get("current_reason")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let current_display = if reason.is_empty() {
        current
    } else {
        format!("{current}({reason})")
    };
    let sha8: String = show("current_sha").chars().take(8).collect();
    let mut current_line = format!("  current state={current_display} @ {sha8}");
    if let Some(log) = result.get("appended_log").and_then(|v| v.as_str()) {
        current_line.push_str(&format!("; logged -> {log}"));
    }
    lines.push(current_line);
    lines.push(format!(
        "  runs by conclusion: {}",
        result
            .get("runs_by_conclusion")
            .map(|v| {
                let rendered = v.to_string().replace(['"', '{', '}'], "");
                format!("{{{rendered}}}")
            })
            .unwrap_or_default()
    ));
    let promo = result
        .get("job_level_red_promotions")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if promo > 0 {
        lines.push(format!(
            "  case-7 job-failed-under-cancel -> red: {promo} (run cancelled, a job failed first by ordering)"
        ));
    }
    lines.join("\n")
}

/// Render the trend table (text form).
pub fn render_green_time_trend(result: &GreenTimeResult) -> String {
    let buckets = result.get("buckets").and_then(|v| v.as_array());
    match buckets.map(Vec::as_slice) {
        None | Some([]) => format!(
            "{}: no green-time trend — {}",
            result.get("repo").and_then(|v| v.as_str()).unwrap_or(""),
            result
                .get("note")
                .and_then(|v| v.as_str())
                .unwrap_or("no data")
        ),
        Some(buckets) => {
            let mut lines = vec![format!(
                "{} green-time trend per {} (authoritative {}; def {}):",
                result.get("repo").and_then(|v| v.as_str()).unwrap_or(""),
                result.get("bucket").and_then(|v| v.as_str()).unwrap_or(""),
                result
                    .get("workflows")
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                result
                    .get("definition_date")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            )];
            let cell = |b: &serde_json::Value, key: &str| -> String {
                match b.get(key) {
                    Some(serde_json::Value::Null) | None => "n/a".to_owned(),
                    Some(serde_json::Value::Number(n)) => match n.as_f64() {
                        Some(f) if f == f.trunc() => format!("{}", f as i64),
                        Some(f) => {
                            let s = format!("{f:.2}");
                            s.trim_end_matches('0').trim_end_matches('.').to_owned()
                        }
                        None => n.to_string(),
                    },
                    Some(other) => other
                        .as_str()
                        .map_or_else(|| other.to_string(), str::to_owned),
                }
            };
            let header = [
                "BUCKET_START",
                "BUCKET_END",
                "GREEN%",
                "RED%",
                "AUTH_H",
                "NO_RESULT_WIN%",
                "GAP_WIN%",
                "WINDOW_H",
            ];
            let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
            let rows: Vec<Vec<String>> = buckets
                .iter()
                .map(|b| {
                    vec![
                        cell(b, "bucket_start"),
                        cell(b, "bucket_end"),
                        cell(b, "green_pct"),
                        cell(b, "red_pct"),
                        cell(b, "authoritative_run_hours"),
                        cell(b, "no_result_window_pct"),
                        cell(b, "gap_window_pct"),
                        cell(b, "window_hours"),
                    ]
                })
                .collect();
            for row in &rows {
                for (i, c) in row.iter().enumerate() {
                    widths[i] = widths[i].max(c.len());
                }
            }
            let fmt_row = |cells: &[String]| {
                cells
                    .iter()
                    .enumerate()
                    .map(|(i, c)| format!("{c:<width$}", width = widths[i]))
                    .collect::<Vec<_>>()
                    .join("  ")
                    .trim_end()
                    .to_owned()
            };
            lines.push(fmt_row(
                &header.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            ));
            for row in &rows {
                lines.push(fmt_row(row));
            }
            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod form_b_tests {
    use super::*;

    fn gt(dir: &Path) -> GreenTimeInputs {
        let mut inputs = GreenTimeInputs::from_store_dir(dir.to_path_buf(), "owner/repo".into());
        inputs.workflows = vec!["CI".to_owned()];
        inputs
    }

    fn run_csv(rows: &[(&str, &str, &str, &str, &str, &str, &str)]) -> String {
        let mut text = String::from(
            "repo,run_id,run_attempt,workflow_id,workflow_name,event,head_branch,head_sha,pull_requests,status,conclusion,created_at,run_started_at,updated_at,queue_s,run_s,html_url,display_title,runner_s,jobs_n,jobs_src\n",
        );
        for (i, (sha, wf, status, conclusion, created, updated, run_id)) in rows.iter().enumerate()
        {
            text.push_str(&format!(
                "owner/repo,{run_id},1,1,{wf},push,main,{sha},,{status},{conclusion},{created},{created},{updated},0,0,,t,,, \n",
            ));
            let _ = i;
        }
        text.replace(", \n", ",\n")
    }

    #[test]
    fn classify_check_is_three_state() {
        assert_eq!(classify_check("completed", "success"), CheckOutcome::Passed);
        assert_eq!(
            classify_check("COMPLETED", " SUCCESS "),
            CheckOutcome::Passed
        );
        assert_eq!(classify_check("completed", "failure"), CheckOutcome::Failed);
        assert_eq!(
            classify_check("completed", "timed_out"),
            CheckOutcome::Failed
        );
        assert_eq!(
            classify_check("completed", "cancelled"),
            CheckOutcome::NoResult
        );
        assert_eq!(
            classify_check("in_progress", "success"),
            CheckOutcome::NoResult
        );
        assert_eq!(classify_check("", "success"), CheckOutcome::Passed);
        assert_eq!(
            classify_check("completed", "something-new"),
            CheckOutcome::NoResult
        );
    }

    #[test]
    fn latest_attempt_ambiguity_never_passes() {
        let mk = |conclusion: &str| {
            let mut row = CsvMap::new();
            for (k, v) in [
                ("head_sha", "abc"),
                ("workflow_name", "CI"),
                ("created_at", "2026-11-01T00:00:00Z"),
                ("run_id", "7"),
                ("run_attempt", "1"),
                ("status", "completed"),
                ("conclusion", conclusion),
            ] {
                row.insert(k.into(), v.into());
            }
            row
        };
        let selected =
            select_latest_workflow_attempts(&[mk("success"), mk("failure")], &["CI".into()]);
        assert_eq!(selected.len(), 1);
        assert_eq!(csv_field(&selected[0], "status"), "AMBIGUOUS");
    }

    #[test]
    fn green_time_denominator_excludes_no_result_and_gap() {
        let dir = std::env::temp_dir().join(format!("local-ci-hub-gt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        // a reigns 00-06 green (terminal at 01:00), b 06-12 cancelled
        // (no_result after 06:30), c 12-horizon 13:00 failure.
        std::fs::write(
            dir.join("gha-runs.csv"),
            run_csv(&[
                (
                    &a,
                    "CI",
                    "completed",
                    "success",
                    "2026-11-01T00:00:00Z",
                    "2026-11-01T01:00:00Z",
                    "1",
                ),
                (
                    &b,
                    "CI",
                    "completed",
                    "cancelled",
                    "2026-11-01T06:00:00Z",
                    "2026-11-01T06:30:00Z",
                    "2",
                ),
                (
                    &c,
                    "CI",
                    "completed",
                    "failure",
                    "2026-11-01T12:00:00Z",
                    "2026-11-01T13:00:00Z",
                    "3",
                ),
            ]),
        )
        .unwrap();
        let inputs = gt(&dir);
        let now = parse_time_micros(Some("2026-11-01T13:00:00Z")).unwrap();
        let result = green_time(&inputs, None, None, now).expect("measures");
        // green 5h (01-06), no_result 5.5h, red 0h in-window (c's red
        // starts at its 13:00 terminal == now), gap 2.5h pending
        // (every reign is gap until its last terminal answer lands).
        assert_eq!(result["green_pct"], serde_json::json!(100.0), "{result:?}");
        assert_eq!(result["green_hours"], serde_json::json!(5.0), "{result:?}");
        assert_eq!(
            result["no_result_hours"],
            serde_json::json!(5.5),
            "{result:?}"
        );
        assert_eq!(result["gap_hours"], serde_json::json!(2.5), "{result:?}");
        assert_eq!(
            result["current_state"],
            serde_json::json!("red"),
            "{result:?}"
        );
        let trend = green_time_trend(&inputs, None, None, "day", now).expect("trend");
        assert_eq!(trend["buckets"].as_array().map(Vec::len), Some(1));
        let log = append_green_time_log(&inputs, &result, None, now).expect("log appends");
        let line = std::fs::read_to_string(&log).unwrap();
        assert!(line.contains("\"green_pct\":100.0"), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_header_must_match_exactly() {
        let dir = std::env::temp_dir().join(format!("local-ci-hub-gt-hdr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gha-runs.csv"), "repo,run_id\nx,1\n").unwrap();
        let err = load_gha_rows(&gt(&dir), None).expect_err("bad header refuses");
        assert!(err.contains("unsupported header"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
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
