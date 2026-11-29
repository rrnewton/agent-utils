//! Branch-history questions over folded terminal rows: the newest
//! fully-green commit and the first bad commit for one cell.
//!
//! The consumer's versions of these verbs also evaluate tree
//! matches, gate-schema floors, ledger freshness and an answer
//! cache. This core deliberately does not: every report carries
//! those names in `not_evaluated`, so a narrowed answer is never
//! printed as if it were the whole question.

use crate::pyjson::PyValue;
use crate::verdict::{
    assess_refs, counted, disposition, gate_is_red, Disposition, Policy, Verdict,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

/// Consumer accretions this core does not evaluate yet.
pub const NEWEST_GREEN_NOT_EVALUATED: &[&str] = &[
    "tree-match",
    "gate-schema-floors",
    "ledger-freshness",
    "answer-cache",
    "admission-floor-proofs",
];

/// Report schema version for history answers.
pub const HISTORY_REPORT_SCHEMA: u32 = 1;

/// Largest first-parent window a history question may walk. The
/// cap is explicit because whole-repository history is not a
/// safe unbounded default for a read verb.
pub const MAX_HISTORY_COMMITS: usize = 100_000;

fn git_output(repo: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = Command::new("git");
    crate::store::clear_git_env(&mut command);
    command
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null());
    command
        .output()
        .map_err(|e| format!("git {} could not run in {}: {e}", args[0], repo.display()))
}

/// Resolve a branch argument to exactly one existing branch ref.
///
/// Accepted: a local branch name, a remote-tracking branch name,
/// a fully-qualified `refs/heads/...` or `refs/remotes/...`, and
/// `HEAD` only when it is symbolic to a branch. Revision syntax
/// (ranges, `^`/`~` suffixes, reflog syntax, tags and raw SHAs) is
/// refused by name: these verbs answer questions about a branch.
fn resolve_branch_ref(repo: &Path, branch_ref: &str) -> Result<String, String> {
    if branch_ref.is_empty()
        || branch_ref.starts_with('-')
        || branch_ref.starts_with('/')
        || branch_ref.ends_with('/')
        || branch_ref.ends_with(".lock")
        || branch_ref
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '^' | '~' | ':'))
        || branch_ref.contains("..")
        || branch_ref.contains("@{")
    {
        return Err(format!(
            "branch ref {branch_ref:?} is not a plain branch name"
        ));
    }
    let candidates: Vec<String> = if branch_ref == "HEAD" {
        let output = git_output(repo, &["symbolic-ref", "--quiet", "HEAD"])?;
        if !output.status.success() {
            return Err("branch ref \"HEAD\" is detached; name a branch instead".to_owned());
        }
        let target = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !target.starts_with("refs/heads/") && !target.starts_with("refs/remotes/") {
            return Err(format!(
                "branch ref \"HEAD\" points at {target:?}, which is not a branch"
            ));
        }
        vec![target]
    } else if branch_ref.starts_with("refs/") {
        if !branch_ref.starts_with("refs/heads/") && !branch_ref.starts_with("refs/remotes/") {
            return Err(format!(
                "branch ref {branch_ref:?} is not under refs/heads or refs/remotes"
            ));
        }
        vec![branch_ref.to_owned()]
    } else {
        vec![
            format!("refs/heads/{branch_ref}"),
            format!("refs/remotes/{branch_ref}"),
        ]
    };
    let mut resolved: Vec<String> = Vec::new();
    for candidate in candidates {
        let shown = git_output(repo, &["show-ref", "--verify", "--quiet", &candidate])?;
        if !shown.status.success() {
            continue;
        }
        let verify = git_output(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{candidate}^{{commit}}"),
            ],
        )?;
        if verify.status.success() {
            resolved.push(candidate);
        }
    }
    match resolved.len() {
        1 => Ok(resolved.into_iter().next().unwrap_or_default()),
        0 => Err(format!(
            "branch ref {branch_ref:?} does not resolve to an existing branch in {}",
            repo.display()
        )),
        _ => Err(format!(
            "branch ref {branch_ref:?} is ambiguous in {}: it matches {}; use a fully-qualified ref",
            repo.display(),
            resolved.join(", ")
        )),
    }
}

/// The source repository's default branch ref: `origin/HEAD`'s
/// target when present, else this checkout's symbolic `HEAD`,
/// else a local `main`, then `master`. An undeterminable default
/// refuses by name instead of silently using some other ref.
pub fn default_branch_ref(repo: &Path) -> Result<String, String> {
    default_branch_ref_with_note(repo).map(|(branch, _)| branch)
}

/// [`default_branch_ref`], also reporting when a configured
/// symbolic default existed but was unusable and a fallback
/// branch was used instead, so the fallback is never silent.
pub fn default_branch_ref_with_note(repo: &Path) -> Result<(String, Option<String>), String> {
    let mut notes: Vec<String> = Vec::new();
    for symref in ["refs/remotes/origin/HEAD", "HEAD"] {
        let output = git_output(repo, &["symbolic-ref", "--quiet", symref])?;
        if output.status.success() {
            let target = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            match resolve_branch_ref(repo, &target) {
                Ok(canonical) => {
                    let note = (!notes.is_empty()).then(|| notes.join("; "));
                    return Ok((canonical, note));
                }
                Err(_) => notes.push(format!("{symref} -> {target} is not a usable branch")),
            }
        } else if symref == "HEAD" {
            notes.push("HEAD is detached".to_owned());
        }
    }
    for name in ["main", "master"] {
        if let Ok(canonical) = resolve_branch_ref(repo, name) {
            let note = (!notes.is_empty()).then(|| {
                format!(
                    "{}; using local {}",
                    notes.join("; "),
                    canonical.trim_start_matches("refs/heads/")
                )
            });
            return Ok((canonical, note));
        }
    }
    Err(format!(
        "could not determine the default branch of {}; pass --branch",
        repo.display()
    ))
}

/// First-parent history of a branch, newest first, capped at
/// `max_commits` (1..=[`MAX_HISTORY_COMMITS`]). Read-only: never
/// fetches or lazily fetches, so the answer is about the refs
/// this checkout already has.
pub fn first_parent_history(
    repo: &Path,
    branch_ref: &str,
    max_commits: usize,
) -> Result<Vec<String>, String> {
    if max_commits == 0 || max_commits > MAX_HISTORY_COMMITS {
        return Err(format!(
            "--max-commits must be within 1..={MAX_HISTORY_COMMITS}, got {max_commits}"
        ));
    }
    let canonical = resolve_branch_ref(repo, branch_ref)?;
    let output = git_output(
        repo,
        &[
            "rev-list",
            "--first-parent",
            &format!("--max-count={max_commits}"),
            "--end-of-options",
            &canonical,
            "--",
        ],
    )?;
    if !output.status.success() {
        return Err(format!(
            "git rev-list --first-parent {branch_ref} failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|e| format!("git rev-list output is not UTF-8: {e}"))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn rows_by_commit(rows: &[PyValue]) -> BTreeMap<&str, Vec<&PyValue>> {
    let mut grouped: BTreeMap<&str, Vec<&PyValue>> = BTreeMap::new();
    for row in rows {
        if let Some(commit) = row.get("commit").and_then(PyValue::as_str) {
            grouped.entry(commit).or_default().push(row);
        }
    }
    grouped
}

/// One newest-green answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewestGreenReport {
    /// Report schema version (1).
    pub schema_version: u32,
    /// `GREEN`, `FAILED`, `NO-QUALIFYING` or `NOT-VALIDATED`.
    pub verdict: &'static str,
    /// Process exit code for the verdict: 0, 3 or 4.
    pub exit_code: i32,
    /// Branch ref as queried.
    pub branch: String,
    /// First (newest) commit of the walked window, when non-empty.
    pub branch_tip: Option<String>,
    /// Oldest commit of the walked window, when non-empty.
    pub range_oldest_commit: Option<String>,
    /// Commits in the walked window.
    pub branch_commits_in_range: usize,
    /// Window commits with at least one counted folded row.
    pub recorded_commits_in_range: usize,
    /// Window commits whose latest assessment qualifies.
    pub full_green_commits_in_range: usize,
    /// Window commits latched by a genuine failure.
    pub failed_commits_in_range: usize,
    /// The newest qualifying commit, when found.
    pub green_sha: Option<String>,
    /// First-parent commits newer than the green commit.
    pub commits_after_green: Option<usize>,
    /// Consumer behaviours this core did not evaluate.
    pub not_evaluated: Vec<&'static str>,
}

impl NewestGreenReport {
    /// Exit code for this answer.
    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }
}

/// Answer the newest-green question over `history` (newest first)
/// using folded `rows` and the qualifying predicate. Absence is
/// never green: a commit with no counted row cannot be the answer.
pub fn newest_green(
    rows: &[PyValue],
    history: &[String],
    branch: &str,
    policy: &Policy,
) -> NewestGreenReport {
    let grouped = rows_by_commit(rows);
    let mut recorded = 0_usize;
    let mut full_green = 0_usize;
    let mut failed = 0_usize;
    let mut green: Option<(usize, String)> = None;
    for (index, sha) in history.iter().enumerate() {
        let commit_rows: Vec<&PyValue> = grouped.get(sha.as_str()).cloned().unwrap_or_default();
        let assessment = assess_refs(&commit_rows, sha, policy);
        match assessment.verdict {
            Verdict::Qualified => {
                recorded += 1;
                full_green += 1;
                if green.is_none() {
                    green = Some((index, sha.clone()));
                }
            }
            Verdict::NotQualified => {
                recorded += 1;
                if assessment.reason == "genuine-failure-on-record" {
                    failed += 1;
                }
            }
            Verdict::NoResult => {}
        }
    }
    let (verdict, exit_code): (&'static str, i32) = if green.is_some() {
        ("GREEN", 0)
    } else if failed > 0 {
        ("FAILED", 3)
    } else if recorded > 0 {
        // Recorded, but no row qualified and none latched a
        // genuine failure: that is not a failure verdict.
        ("NO-QUALIFYING", 3)
    } else {
        ("NOT-VALIDATED", 4)
    };
    NewestGreenReport {
        schema_version: HISTORY_REPORT_SCHEMA,
        verdict,
        exit_code,
        branch: branch.to_owned(),
        branch_tip: history.first().cloned(),
        range_oldest_commit: history.last().cloned(),
        branch_commits_in_range: history.len(),
        recorded_commits_in_range: recorded,
        full_green_commits_in_range: full_green,
        failed_commits_in_range: failed,
        green_sha: green.as_ref().map(|(_, sha)| sha.clone()),
        commits_after_green: green.as_ref().map(|(index, _)| *index),
        not_evaluated: NEWEST_GREEN_NOT_EVALUATED.to_vec(),
    }
}

/// One cell's outcome on one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellOutcome {
    Pass,
    Fail,
}

type OutcomesByIdentity = BTreeMap<String, (bool, bool)>;

/// Which evidence family a first-bad query selects. A typed
/// identity is the five identity fields as a JSON array of
/// strings, compared as a parsed list — never as raw text.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedCellQuery {
    Any(String),
    Gate(String),
    Cell(Vec<String>),
}

/// Validate a first-bad cell query. A `cell:` query must be a
/// JSON array of exactly five strings
/// (`cell:["lane","category","test","mode","backend"]`); an
/// unparseable or wrong-shaped one refuses here instead of
/// silently matching nothing.
pub fn validate_cell_query(query: &str) -> Result<(), String> {
    parse_cell_query(query).map(|_| ())
}

fn parse_cell_query(query: &str) -> Result<ParsedCellQuery, String> {
    if let Some(name) = query.strip_prefix("gate:") {
        if name.is_empty() {
            return Err("gate query must name a gate: gate:<name>".to_owned());
        }
        Ok(ParsedCellQuery::Gate(name.to_owned()))
    } else if let Some(payload) = query.strip_prefix("cell:") {
        let value: serde_json::Value = serde_json::from_str(payload).map_err(|_| {
            "cell query must be a JSON array: cell:[\"lane\",\"category\",\"test\",\"mode\",\"backend\"]"
                .to_owned()
        })?;
        let Some(parts) = value.as_array() else {
            return Err(
                "cell query must be a JSON array: cell:[\"lane\",\"category\",\"test\",\"mode\",\"backend\"]"
                    .to_owned(),
            );
        };
        if parts.len() != 5 || parts.iter().any(|part| !part.is_string()) {
            return Err(
                "cell query must be exactly five strings: cell:[\"lane\",\"category\",\"test\",\"mode\",\"backend\"]"
                    .to_owned(),
            );
        }
        Ok(ParsedCellQuery::Cell(
            parts
                .iter()
                .map(|part| part.as_str().unwrap_or_default().to_owned())
                .collect(),
        ))
    } else if query.is_empty() {
        Err("cell query must not be empty".to_owned())
    } else {
        Ok(ParsedCellQuery::Any(query.to_owned()))
    }
}

/// Observable outcomes for `query` over one commit's rows, keyed
/// by FULL identity (`gate:<name>` or `cell:<joined identity>`)
/// as (any pass, any fail) pairs: identities are never pooled,
/// so one mode breaking while another passes cannot read as one
/// flaky cell. Only rows the qualifying predicate would count
/// and classify as Qualifying or Failed bear cell evidence:
/// other repositories' rows, dirty or unanchored rows,
/// truncated/needs-rerun rows and environment faults are
/// withheld exactly as `assess` withholds them. Vocabulary is
/// the predicate's: gates are red by `gate_is_red`; passes are
/// exactly pass/passed; typed cells add their canonical states
/// compared-and-matched (pass) and compared-and-diverged (fail).
fn cell_outcomes_by_identity(
    rows: &[&PyValue],
    commit: &str,
    query: &ParsedCellQuery,
    policy: &Policy,
) -> OutcomesByIdentity {
    fn classify(text: &str) -> Option<CellOutcome> {
        // Exact vocabulary only, matching gate_is_red's case
        // sensitivity: "FAIL" or "Error" is non-evidence here.
        match text {
            "pass" | "passed" | "compared-and-matched" => Some(CellOutcome::Pass),
            "fail" | "failed" | "timeout" | "compared-and-diverged" => Some(CellOutcome::Fail),
            _ => None,
        }
    }
    fn typed_outcome(cell: &PyValue) -> Option<CellOutcome> {
        // The canonical typed shape carries its state inside
        // cell_verdict; that object, when present, is the only
        // authority. An unknown or non-comparing state is
        // non-evidence and never borrows another field.
        if let Some(verdict) = cell.get("cell_verdict") {
            return match verdict.get("state").and_then(PyValue::as_str) {
                Some("compared-and-matched") => Some(CellOutcome::Pass),
                Some("compared-and-diverged") => Some(CellOutcome::Fail),
                _ => None,
            };
        }
        for key in ["result", "outcome", "status", "state"] {
            if let Some(value) = cell.get(key) {
                return value.as_str().and_then(classify);
            }
        }
        None
    }
    let mut by_identity: OutcomesByIdentity = BTreeMap::new();
    let mut note = |identity: String, outcome: Option<CellOutcome>| {
        if let Some(outcome) = outcome {
            let entry = by_identity.entry(identity).or_default();
            match outcome {
                CellOutcome::Pass => entry.0 = true,
                CellOutcome::Fail => entry.1 = true,
            }
        }
    };
    for row in rows {
        if !counted(row, policy)
            || !matches!(
                disposition(row, commit, policy),
                Disposition::Qualifying | Disposition::Failed
            )
        {
            continue;
        }
        if !matches!(query, ParsedCellQuery::Cell(_)) {
            if let Some(PyValue::Array(gates)) = row.get("gates") {
                for gate in gates {
                    let Some(name) = gate.get("name").and_then(PyValue::as_str) else {
                        continue;
                    };
                    let gate_query = match query {
                        ParsedCellQuery::Any(value) | ParsedCellQuery::Gate(value) => value,
                        ParsedCellQuery::Cell(_) => "",
                    };
                    if name != gate_query {
                        continue;
                    }
                    if matches!(gate.get("aborted"), Some(PyValue::Bool(true))) {
                        continue;
                    }
                    let identity = format!("gate:{name}");
                    if gate_is_red(gate) {
                        note(identity, Some(CellOutcome::Fail));
                        continue;
                    }
                    let text = match gate.get("result") {
                        Some(value) if value.truthy() => value.as_str().unwrap_or(""),
                        _ => gate.get("kind").and_then(PyValue::as_str).unwrap_or(""),
                    };
                    if let Some(CellOutcome::Pass) = classify(text) {
                        note(identity, Some(CellOutcome::Pass));
                    }
                }
            }
        }
        if matches!(query, ParsedCellQuery::Gate(_)) {
            continue;
        }
        let Some(cells) = row
            .get("cell_results")
            .and_then(|evidence| evidence.get("cells"))
        else {
            continue;
        };
        let Some(PyValue::Array(cells)) = Some(cells) else {
            continue;
        };
        for cell in cells {
            // Present-but-non-string identity fields refuse the
            // cell outright: folding them to "" could collide
            // two distinct identities into one.
            let raw_field = |key: &str| -> Result<&str, ()> {
                match cell.get(key) {
                    None | Some(PyValue::Null) => Ok(""),
                    Some(value) => value.as_str().ok_or(()),
                }
            };
            let fields: Result<Vec<String>, ()> = ["lane", "category", "test", "mode", "backend"]
                .iter()
                .map(|key| raw_field(key).map(str::to_owned))
                .collect();
            let (Ok(mut fields), Ok(name)) = (fields, raw_field("name")) else {
                continue;
            };
            if fields[2].is_empty() {
                fields[2] = name.to_owned();
            }
            if fields[2].is_empty() {
                continue;
            }
            // Identity is the JSON encoding of the five-field
            // tuple: injective even when a part contains '/' or
            // a neighboring part is empty.
            let identity_display = serde_json::Value::Array(
                fields
                    .iter()
                    .map(|part| serde_json::Value::String(part.clone()))
                    .collect(),
            )
            .to_string();
            let matches = match query {
                ParsedCellQuery::Cell(parts) => fields == *parts,
                ParsedCellQuery::Any(value) => {
                    fields[2] == *value || name == value || identity_display == *value
                }
                ParsedCellQuery::Gate(_) => false,
            };
            if !matches {
                continue;
            }
            note(format!("cell:{identity_display}"), typed_outcome(cell));
        }
    }
    by_identity
}

/// One first-bad answer for one named cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FirstBadReport {
    /// Report schema version (1).
    pub schema_version: u32,
    /// `FIRST-BAD`, `INDETERMINATE`, `FLAKY`, `AMBIGUOUS`,
    /// `FAILURE-WITHOUT-KNOWN-GOOD`, `TIP-GREEN` or `NO-EVIDENCE`.
    pub verdict: &'static str,
    /// Process exit code: 0, 75, 75, 2, 3, 4 or 4 respectively.
    /// Here 75 means indeterminate/flaky evidence (rerun a full
    /// clean validation to localize; a targeted rerun adds no
    /// counted evidence), reused from the could-not-run class.
    pub exit_code: i32,
    /// Branch ref as queried.
    pub branch: String,
    /// Cell query as given.
    pub query: String,
    /// Full identities the query matched (`gate:<name>` or
    /// `cell:<JSON five-string tuple>`), sorted. More than one is an
    /// ambiguous query and names no culprit.
    pub matched_identities: Vec<String>,
    /// Whether the branch tip commit itself has a cell record.
    pub branch_tip_recorded: bool,
    /// Branch commits in the window with no observable outcome
    /// for the selected identity.
    pub unrecorded_commits_in_window: usize,
    /// Whether naming this endpoint assumes the break persisted
    /// across unrecorded commits (a transition window or a gap
    /// inside the failing segment).
    pub blame_assumes_persistence_across_gap: bool,
    /// Operator hint for verdicts whose next step is not obvious
    /// from the verdict alone.
    pub hint: Option<&'static str>,
    /// The localized first bad commit (`FIRST-BAD`), the newer
    /// failing endpoint (`INDETERMINATE`/`FLAKY`), or the
    /// earliest recorded failure of the current segment
    /// (`FAILURE-WITHOUT-KNOWN-GOOD`).
    pub first_bad_sha: Option<String>,
    /// The newest good commit at or before the transition.
    pub last_good_sha: Option<String>,
    /// Window commits with at least one observable outcome.
    pub commits_with_cell_record: usize,
    /// Commits strictly between last good and first bad.
    pub commits_between: usize,
    /// Whether the first bad commit also carries a pass.
    pub first_bad_commit_has_mixed_outcomes: bool,
    /// For `INDETERMINATE`: the window-halving commit to probe.
    pub bisect_probe: Option<String>,
    /// Consumer behaviours this core did not evaluate.
    pub not_evaluated: Vec<&'static str>,
}

impl FirstBadReport {
    /// Exit code for this answer.
    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }
}

/// One commit's aggregate cell class for first-bad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellClass {
    Good,
    Bad,
    Flaky,
}

/// Answer the first-bad question for `query` over `history`
/// (newest first), anchored on the tip: only the newest
/// pass-to-fail transition whose failure still reaches the
/// newest recorded outcome can be blamed. A healed historical
/// failure (a later pass exists) answers `TIP-GREEN`, never a
/// culprit; a first bad commit is named only when the
/// immediately older branch commit is good; a wider window is
/// `INDETERMINATE` (75) with a bisect probe; a commit carrying
/// both a pass and a fail is `FLAKY` (75), its own verdict.
pub fn first_bad(
    rows: &[PyValue],
    history: &[String],
    branch: &str,
    query: &str,
    policy: &Policy,
) -> FirstBadReport {
    let parsed_query = match parse_cell_query(query) {
        Ok(parsed) => parsed,
        Err(_) => {
            return FirstBadReport {
                schema_version: HISTORY_REPORT_SCHEMA,
                verdict: "BAD-QUERY",
                exit_code: 2,
                branch: branch.to_owned(),
                query: query.to_owned(),
                matched_identities: Vec::new(),
                branch_tip_recorded: false,
                unrecorded_commits_in_window: history.len(),
                blame_assumes_persistence_across_gap: false,
                hint: Some(
                    "cell query must be a JSON array: cell:[\"lane\",\"category\",\"test\",\"mode\",\"backend\"]",
                ),
                first_bad_sha: None,
                last_good_sha: None,
                commits_with_cell_record: 0,
                commits_between: 0,
                first_bad_commit_has_mixed_outcomes: false,
                bisect_probe: None,
                not_evaluated: NEWEST_GREEN_NOT_EVALUATED.to_vec(),
            };
        }
    };
    let grouped = rows_by_commit(rows);
    // Discover every full identity the query matches first:
    // pooling two identities would manufacture flaky commits.
    let mut per_commit: Vec<(String, OutcomesByIdentity)> = Vec::new();
    let mut matched: Vec<String> = Vec::new();
    for sha in history.iter().rev() {
        let commit_rows: Vec<&PyValue> = grouped.get(sha.as_str()).cloned().unwrap_or_default();
        let by_identity = cell_outcomes_by_identity(&commit_rows, sha, &parsed_query, policy);
        for identity in by_identity.keys() {
            if !matched.contains(identity) {
                matched.push(identity.clone());
            }
        }
        per_commit.push((sha.clone(), by_identity));
    }
    matched.sort();
    let recorded_any = per_commit
        .iter()
        .filter(|(_, by_identity)| !by_identity.is_empty())
        .count();
    // Oldest to newest, one class for the selected identity.
    let mut timeline: Vec<(String, CellClass)> = Vec::new();
    if matched.len() == 1 {
        let selected = &matched[0];
        for (sha, by_identity) in &per_commit {
            let class = match by_identity.get(selected) {
                Some((true, true)) => Some(CellClass::Flaky),
                Some((true, false)) => Some(CellClass::Good),
                Some((false, true)) => Some(CellClass::Bad),
                _ => None,
            };
            if let Some(class) = class {
                timeline.push((sha.clone(), class));
            }
        }
    }
    let recorded = if matched.len() > 1 {
        recorded_any
    } else {
        timeline.len()
    };
    let tip_recorded = history
        .first()
        .is_some_and(|tip| timeline.iter().any(|(sha, _)| sha == tip));
    let unrecorded = history.len().saturating_sub(recorded);
    let between_of = |a: &str, b: &str| -> (usize, Option<String>) {
        let ai = history.iter().position(|sha| sha == a).unwrap_or(0);
        let bi = history.iter().position(|sha| sha == b).unwrap_or(0);
        let between = ai.abs_diff(bi).saturating_sub(1);
        let probe = (between > 0)
            .then(|| history.get((ai.min(bi) + ai.max(bi)) / 2).cloned())
            .flatten();
        (between, probe)
    };
    let base =
        |verdict, exit_code, first_bad_sha, last_good_sha, between, mixed, probe, persist, hint| {
            FirstBadReport {
                schema_version: HISTORY_REPORT_SCHEMA,
                verdict,
                exit_code,
                branch: branch.to_owned(),
                query: query.to_owned(),
                matched_identities: matched.clone(),
                branch_tip_recorded: tip_recorded,
                unrecorded_commits_in_window: unrecorded,
                blame_assumes_persistence_across_gap: persist,
                hint,
                first_bad_sha,
                last_good_sha,
                commits_with_cell_record: recorded,
                commits_between: between,
                first_bad_commit_has_mixed_outcomes: mixed,
                bisect_probe: probe,
                not_evaluated: NEWEST_GREEN_NOT_EVALUATED.to_vec(),
            }
        };
    if matched.len() > 1 {
        return base(
            "AMBIGUOUS",
            2,
            None,
            None,
            0,
            false,
            None,
            false,
            Some(
                "refine the query to one full identity, e.g. cell:[\"lane\",\"category\",\"test\",\"mode\",\"backend\"]",
            ),
        );
    }
    if recorded == 0 {
        return base(
            "NO-EVIDENCE",
            4,
            None,
            None,
            0,
            false,
            None,
            false,
            Some("no such identity in the walked window (check the query spelling)"),
        );
    }
    let last_good_before = |timeline: &[(String, CellClass)], end: usize| {
        timeline[..end]
            .iter()
            .rev()
            .find(|(_, class)| *class == CellClass::Good)
            .map(|(sha, _)| sha.clone())
    };
    let branch_index = |sha: &str| history.iter().position(|item| item == sha).unwrap_or(0);
    // Whether recorded commits in timeline[from..=to] skip any
    // branch commit: blaming across that span assumes the break
    // persisted through the unrecorded commits inside it.
    let segment_has_gap = |from: usize, to: usize| -> bool {
        let branch_span = branch_index(&timeline[from].0).abs_diff(branch_index(&timeline[to].0));
        branch_span > from.abs_diff(to)
    };
    let (latest_sha, latest_class) = timeline[timeline.len() - 1].clone();
    match latest_class {
        CellClass::Good => base(
            "TIP-GREEN",
            4,
            None,
            Some(latest_sha.clone()),
            0,
            false,
            None,
            false,
            None,
        ),
        CellClass::Flaky => {
            let good = last_good_before(&timeline, timeline.len() - 1);
            let (between, _) = good
                .as_deref()
                .map(|good| between_of(good, &latest_sha))
                .unwrap_or((0, None));
            base(
                "FLAKY",
                75,
                Some(latest_sha.clone()),
                good,
                between,
                true,
                // The useful probe is the flaky commit itself:
                // rerun it (full clean) before bisecting past it.
                Some(latest_sha),
                between > 0,
                Some("rerun the flaky commit with a full clean validation"),
            )
        }
        CellClass::Bad => {
            // Walk back over the current failing segment only:
            // older healed failures are history, not this break.
            let mut start = timeline.len() - 1;
            while start > 0 && timeline[start - 1].1 == CellClass::Bad {
                start -= 1;
            }
            if start > 0 && timeline[start - 1].1 == CellClass::Flaky {
                let flaky_sha = timeline[start - 1].0.clone();
                let good = last_good_before(&timeline, start - 1);
                let (between, _) = good
                    .as_deref()
                    .map(|good| between_of(good, &flaky_sha))
                    .unwrap_or((0, None));
                let persist = between > 0 || segment_has_gap(start - 1, timeline.len() - 1);
                return base(
                    "FLAKY",
                    75,
                    Some(flaky_sha.clone()),
                    good,
                    between,
                    true,
                    Some(flaky_sha),
                    persist,
                    Some("rerun the flaky commit with a full clean validation"),
                );
            }
            let bad_sha = timeline[start].0.clone();
            let segment_gap = segment_has_gap(start, timeline.len() - 1);
            let Some(good_sha) = last_good_before(&timeline, start) else {
                return base(
                    "FAILURE-WITHOUT-KNOWN-GOOD",
                    3,
                    Some(bad_sha),
                    None,
                    0,
                    false,
                    None,
                    segment_gap,
                    Some("window may be too small; widen --max-commits"),
                );
            };
            let (between, probe) = between_of(&good_sha, &bad_sha);
            if between == 0 {
                base(
                    "FIRST-BAD",
                    0,
                    Some(bad_sha),
                    Some(good_sha),
                    0,
                    false,
                    None,
                    segment_gap,
                    None,
                )
            } else {
                base(
                    "INDETERMINATE",
                    75,
                    Some(bad_sha),
                    Some(good_sha),
                    between,
                    false,
                    probe,
                    true,
                    Some("run a full clean validation at the bisect probe"),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyjson::PyValue as V;

    fn s(text: &str) -> V {
        V::Str(text.to_owned())
    }

    fn int(number: i64) -> V {
        V::Int(number.to_string())
    }

    fn sha(n: u8) -> String {
        format!("{n:02x}").repeat(20)
    }

    // Minimal qualifying schema-5 row (the verdict module owns
    // the clause list; this mirrors its happy row).
    fn row(commit: &str, result: &str) -> V {
        V::Object(vec![
            ("commit".to_owned(), s(commit)),
            ("commit_anchored".to_owned(), V::Bool(true)),
            ("tree_dirty".to_owned(), V::Bool(false)),
            ("profile".to_owned(), s("full")),
            ("selection_mode".to_owned(), s("full")),
            ("result".to_owned(), s(result)),
            (
                "failures".to_owned(),
                int(if result == "pass" { 0 } else { 1 }),
            ),
            ("executed_tests".to_owned(), int(10)),
            (
                "passed_tests".to_owned(),
                int(if result == "pass" { 10 } else { 9 }),
            ),
            ("filtered_tests".to_owned(), int(0)),
            ("schema_version".to_owned(), int(5)),
            ("gates_run".to_owned(), int(5)),
            ("gates_expected".to_owned(), int(5)),
            ("finished_at".to_owned(), s("2030-01-01T00:00:00Z")),
            ("base_sha".to_owned(), s(&"b".repeat(40))),
            ("base_tree".to_owned(), s(&"c".repeat(40))),
            (
                "coverage".to_owned(),
                V::Object(vec![
                    ("planned_test_nodes".to_owned(), int(10)),
                    ("executed_test_nodes".to_owned(), int(10)),
                    ("zero_executed_nodes".to_owned(), V::Array(vec![])),
                    ("absent_nodes".to_owned(), V::Array(vec![])),
                ]),
            ),
        ])
    }

    // A row whose typed cell evidence carries the exact
    // canonical shape digest.rs accepts (state inside
    // cell_verdict), so history tests cannot drift from the
    // real ledger shape. Asserts the digest path chose the
    // typed serialization, not the raw fallback.
    fn typed_row(commit: &str, result: &str, cells: &[(&str, &str, &str, &str, &str, &str)]) -> V {
        fn verdict(state: &str) -> V {
            if matches!(
                state,
                "performs-no-comparison-by-design" | "unavailable-with-reason"
            ) {
                return V::Object(vec![
                    ("state".to_owned(), s(state)),
                    ("comparison_tier".to_owned(), s("canonical-bitwise")),
                    ("reason".to_owned(), s("fixture")),
                ]);
            }
            V::Object(vec![
                ("state".to_owned(), s(state)),
                ("comparison_tier".to_owned(), s("canonical-bitwise")),
                (
                    "comparison".to_owned(),
                    V::Object(vec![
                        ("strictness".to_owned(), s("canonical")),
                        ("compare_logs".to_owned(), V::Bool(true)),
                        ("log_scope".to_owned(), s("info")),
                        ("strip_lines".to_owned(), V::Bool(false)),
                        ("canonicalize_addresses".to_owned(), V::Bool(true)),
                        ("full_trace".to_owned(), V::Bool(false)),
                        ("exact_remainder".to_owned(), V::Bool(true)),
                        ("stripped_prefixes".to_owned(), V::Array(vec![])),
                        ("canonicalizations".to_owned(), V::Array(vec![])),
                        ("ignore_lines".to_owned(), V::Bool(false)),
                        ("skip_commit".to_owned(), V::Bool(false)),
                        ("skip_detlog".to_owned(), V::Bool(false)),
                    ]),
                ),
                (
                    "bitwise_parity".to_owned(),
                    V::Bool(state == "compared-and-matched"),
                ),
                ("compared_log_messages".to_owned(), V::Null),
            ])
        }
        fn identity(cell: &(&str, &str, &str, &str, &str, &str)) -> V {
            V::Object(vec![
                ("lane".to_owned(), s(cell.0)),
                ("category".to_owned(), s(cell.1)),
                ("test".to_owned(), s(cell.2)),
                ("mode".to_owned(), s(cell.3)),
                ("backend".to_owned(), s(cell.4)),
            ])
        }
        let mut value = row(commit, result);
        if let V::Object(pairs) = &mut value {
            for (name, field) in pairs.iter_mut() {
                if name == "schema_version" {
                    *field = int(7);
                }
            }
            pairs.push((
                "cell_results".to_owned(),
                V::Object(vec![
                    ("run_id".to_owned(), s("run-typed")),
                    ("validated_head_sha".to_owned(), s(commit)),
                    ("source_tree_dirty".to_owned(), V::Bool(false)),
                    (
                        "selected_count".to_owned(),
                        int(i64::try_from(cells.len()).unwrap_or(0)),
                    ),
                    (
                        "recorded_count".to_owned(),
                        int(i64::try_from(cells.len()).unwrap_or(0)),
                    ),
                    ("population_sha256".to_owned(), s(&"d".repeat(64))),
                    (
                        "artifact".to_owned(),
                        V::Object(vec![
                            ("path".to_owned(), s("cells.jsonl")),
                            ("sha256".to_owned(), s(&"e".repeat(64))),
                            (
                                "row_count".to_owned(),
                                int(i64::try_from(cells.len()).unwrap_or(0)),
                            ),
                        ]),
                    ),
                    (
                        "selected".to_owned(),
                        V::Array(cells.iter().map(identity).collect()),
                    ),
                    (
                        "cells".to_owned(),
                        V::Array(
                            cells
                                .iter()
                                .map(|cell| {
                                    let V::Object(mut pairs) = identity(cell) else {
                                        unreachable!("identity object")
                                    };
                                    pairs.push(("cell_verdict".to_owned(), verdict(cell.5)));
                                    V::Object(pairs)
                                })
                                .collect(),
                        ),
                    ),
                ]),
            ));
        }
        let canonical = crate::digest::receipt_canonical_json(&value)
            .expect("typed fixture row canonicalizes through the digest path");
        assert!(
            canonical.contains("\"cell_results\":{\"run_id\":\"run-typed\""),
            "digest must take the typed path, not the raw fallback: {canonical}"
        );
        value
    }

    fn with_gate(mut row: V, name: &str, result: &str) -> V {
        if let V::Object(pairs) = &mut row {
            pairs.push((
                "gates".to_owned(),
                V::Array(vec![V::Object(vec![
                    ("name".to_owned(), s(name)),
                    ("result".to_owned(), s(result)),
                ])]),
            ));
        }
        row
    }

    fn history() -> Vec<String> {
        vec![sha(4), sha(3), sha(2), sha(1)]
    }

    #[test]
    fn newest_green_prefers_newest_and_counts() {
        let policy = Policy::default();
        let rows = vec![
            row(&sha(1), "pass"),
            row(&sha(2), "pass"),
            row(&sha(3), "fail"),
        ];
        let report = newest_green(&rows, &history(), "main", &policy);
        assert_eq!(report.verdict, "GREEN");
        assert_eq!(report.exit_code(), 0);
        assert_eq!(report.green_sha.as_deref(), Some(sha(2).as_str()));
        assert_eq!(report.commits_after_green, Some(2));
        assert_eq!(report.recorded_commits_in_range, 3);
        assert_eq!(report.full_green_commits_in_range, 2);
        assert_eq!(report.failed_commits_in_range, 1);
        assert!(report.not_evaluated.contains(&"tree-match"));
    }

    #[test]
    fn newest_green_failed_only_and_no_evidence() {
        let policy = Policy::default();
        let failed = newest_green(&[row(&sha(1), "fail")], &history(), "main", &policy);
        assert_eq!(failed.verdict, "FAILED");
        assert_eq!(failed.exit_code(), 3);
        let empty = newest_green(&[], &history(), "main", &policy);
        assert_eq!(empty.verdict, "NOT-VALIDATED");
        assert_eq!(empty.exit_code(), 4);
        assert_eq!(empty.green_sha, None);
    }

    #[test]
    fn newest_green_recorded_without_failure_is_not_failed() {
        let mut targeted = row(&sha(1), "pass");
        if let V::Object(pairs) = &mut targeted {
            for (name, value) in pairs.iter_mut() {
                if name == "profile" {
                    *value = s("only-portable");
                }
            }
        }
        let report = newest_green(&[targeted], &history(), "main", &Policy::default());
        assert_eq!(report.verdict, "NO-QUALIFYING");
        assert_eq!(report.exit_code(), 3);
        assert_eq!(report.failed_commits_in_range, 0);
    }

    #[test]
    fn first_bad_localizes_adjacent_transition() {
        let rows = vec![
            with_gate(row(&sha(1), "pass"), "cell-a", "pass"),
            with_gate(row(&sha(2), "fail"), "cell-a", "fail"),
        ];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "FIRST-BAD");
        assert_eq!(report.exit_code(), 0);
        assert_eq!(report.first_bad_sha.as_deref(), Some(sha(2).as_str()));
        assert_eq!(report.last_good_sha.as_deref(), Some(sha(1).as_str()));
    }

    #[test]
    fn first_bad_window_is_indeterminate_never_a_culprit() {
        let rows = vec![
            with_gate(row(&sha(1), "pass"), "cell-a", "pass"),
            with_gate(row(&sha(4), "fail"), "cell-a", "fail"),
        ];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "INDETERMINATE");
        assert_eq!(report.exit_code(), 75);
        assert_eq!(report.commits_between, 2);
        assert!(report.bisect_probe.is_some());
    }

    #[test]
    fn first_bad_failure_without_good_and_no_evidence() {
        let rows = vec![with_gate(row(&sha(2), "fail"), "cell-a", "fail")];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "FAILURE-WITHOUT-KNOWN-GOOD");
        assert_eq!(report.exit_code(), 3);
        let empty = first_bad(&[], &history(), "main", "cell-a", &Policy::default());
        assert_eq!(empty.verdict, "NO-EVIDENCE");
        assert_eq!(empty.exit_code(), 4);
        let passing = first_bad(
            &[with_gate(row(&sha(1), "pass"), "cell-a", "pass")],
            &history(),
            "main",
            "cell-a",
            &Policy::default(),
        );
        assert_eq!(passing.verdict, "TIP-GREEN");
        assert_eq!(passing.exit_code(), 4);
        assert_eq!(passing.first_bad_sha, None);
    }

    #[test]
    fn first_bad_anchors_on_the_tip_not_oldest_failure() {
        // Healed, then broken again: the current break is sha(4),
        // never the historical sha(2).
        let rows = vec![
            with_gate(row(&sha(1), "pass"), "cell-a", "pass"),
            with_gate(row(&sha(2), "fail"), "cell-a", "fail"),
            with_gate(row(&sha(3), "pass"), "cell-a", "pass"),
            with_gate(row(&sha(4), "fail"), "cell-a", "fail"),
        ];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "FIRST-BAD");
        assert_eq!(report.first_bad_sha.as_deref(), Some(sha(4).as_str()));
        assert_eq!(report.last_good_sha.as_deref(), Some(sha(3).as_str()));

        // Healed and still green at the newest record: nothing to blame.
        let healed = first_bad(&rows[..3], &history(), "main", "cell-a", &Policy::default());
        assert_eq!(healed.verdict, "TIP-GREEN");
        assert_eq!(healed.exit_code(), 4);
        assert_eq!(healed.first_bad_sha, None);
        assert!(!healed.branch_tip_recorded);
    }

    #[test]
    fn first_bad_flaky_commit_is_its_own_verdict() {
        let mut mixed = with_gate(row(&sha(2), "fail"), "cell-a", "fail");
        if let V::Object(pairs) = &mut mixed {
            if let Some((_, V::Array(gates))) = pairs.iter_mut().find(|(name, _)| name == "gates") {
                gates.push(V::Object(vec![
                    ("name".to_owned(), s("cell-a")),
                    ("result".to_owned(), s("pass")),
                ]));
            }
        }
        let rows = vec![with_gate(row(&sha(1), "pass"), "cell-a", "pass"), mixed];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "FLAKY");
        assert_eq!(report.exit_code(), 75);
        assert!(report.first_bad_commit_has_mixed_outcomes);
    }

    #[test]
    fn first_bad_ignores_rows_the_predicate_withholds() {
        // A tree-dirty (unanchored) failure is Ignored by the
        // predicate, so it cannot become a first-bad culprit.
        let mut dirty = with_gate(row(&sha(2), "fail"), "cell-a", "fail");
        if let V::Object(pairs) = &mut dirty {
            for (name, value) in pairs.iter_mut() {
                if name == "tree_dirty" {
                    *value = V::Bool(true);
                }
            }
        }
        let rows = vec![with_gate(row(&sha(1), "pass"), "cell-a", "pass"), dirty];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "TIP-GREEN");
        assert_eq!(report.commits_with_cell_record, 1);
    }

    #[test]
    fn first_bad_never_pools_distinct_cell_identities() {
        // Same test name, two modes: A breaks at sha(2) and stays
        // broken, B keeps passing. Pooling by test name would
        // read every later commit as pass+fail (FLAKY); grouped
        // by full identity the bare query is ambiguous instead.
        let two_cells = |commit: &str, result: &str, a: &str, b: &str| {
            typed_row(
                commit,
                result,
                &[
                    ("lane", "cat", "cell-a", "mode-a", "backend", a),
                    ("lane", "cat", "cell-a", "mode-b", "backend", b),
                ],
            )
        };
        let rows = vec![
            two_cells(
                &sha(1),
                "pass",
                "compared-and-matched",
                "compared-and-matched",
            ),
            two_cells(
                &sha(2),
                "pass",
                "compared-and-diverged",
                "compared-and-matched",
            ),
        ];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "AMBIGUOUS");
        assert_eq!(report.exit_code(), 2);
        assert_eq!(report.matched_identities.len(), 2, "{report:?}");
        assert_eq!(report.first_bad_sha, None);
        // The full identity for mode-a localizes cleanly.
        let refined = first_bad(
            &rows,
            &history(),
            "main",
            "cell:[\"lane\",\"cat\",\"cell-a\",\"mode-a\",\"backend\"]",
            &Policy::default(),
        );
        assert_eq!(refined.verdict, "FIRST-BAD");
        assert_eq!(refined.first_bad_sha.as_deref(), Some(sha(2).as_str()));
    }

    #[test]
    fn first_bad_identity_encoding_never_collides() {
        // Pairs whose slash-joined forms are identical must stay
        // two identities: an empty neighboring part, and a part
        // containing a slash.
        for cells in [
            vec![
                ("x", "", "t", "m", "b", "compared-and-matched"),
                ("", "x", "t", "m", "b", "compared-and-matched"),
            ],
            vec![
                ("l", "c", "t", "x/y", "z", "compared-and-matched"),
                ("l", "c", "t", "x", "y/z", "compared-and-matched"),
            ],
        ] {
            let diverged: Vec<(&str, &str, &str, &str, &str, &str)> = cells
                .iter()
                .enumerate()
                .map(|(index, cell)| {
                    if index == 0 {
                        (
                            cell.0,
                            cell.1,
                            cell.2,
                            cell.3,
                            cell.4,
                            "compared-and-diverged",
                        )
                    } else {
                        *cell
                    }
                })
                .collect();
            let rows = vec![
                typed_row(&sha(1), "pass", &cells),
                typed_row(&sha(2), "pass", &diverged),
            ];
            let report = first_bad(&rows, &history(), "main", "t", &Policy::default());
            assert_eq!(report.verdict, "AMBIGUOUS", "{report:?}");
            assert_eq!(report.matched_identities.len(), 2, "{report:?}");
        }
    }

    #[test]
    fn first_bad_unknown_typed_state_never_borrows_another_key() {
        let mut mystery = with_gate(row(&sha(2), "pass"), "other", "pass");
        if let V::Object(pairs) = &mut mystery {
            pairs.push((
                "cell_results".to_owned(),
                V::Object(vec![(
                    "cells".to_owned(),
                    V::Array(vec![V::Object(vec![
                        ("lane".to_owned(), s("lane")),
                        ("category".to_owned(), s("cat")),
                        ("test".to_owned(), s("cell-a")),
                        ("mode".to_owned(), s("m")),
                        ("backend".to_owned(), s("b")),
                        ("state".to_owned(), s("pass")),
                        (
                            "cell_verdict".to_owned(),
                            V::Object(vec![("state".to_owned(), s("mystery"))]),
                        ),
                    ])]),
                )]),
            ));
        }
        let rows = vec![with_gate(row(&sha(1), "pass"), "cell-a", "pass"), mystery];
        let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
        assert_eq!(report.verdict, "TIP-GREEN");
        assert_eq!(
            report.commits_with_cell_record, 1,
            "unknown verdict state is non-evidence: {report:?}"
        );
    }

    #[test]
    fn first_bad_canonical_noncomparing_states_are_non_evidence() {
        for state in [
            "performs-no-comparison-by-design",
            "unavailable-with-reason",
        ] {
            let rows = vec![
                with_gate(row(&sha(1), "pass"), "cell-a", "pass"),
                typed_row(
                    &sha(2),
                    "pass",
                    &[("lane", "cat", "cell-a", "mode-a", "backend", state)],
                ),
            ];
            let report = first_bad(&rows, &history(), "main", "cell-a", &Policy::default());
            assert_eq!(report.verdict, "TIP-GREEN", "{state}: {report:?}");
            assert_eq!(
                report.commits_with_cell_record, 1,
                "{state} must not count as evidence: {report:?}"
            );
        }
    }

    #[test]
    fn branch_resolution_refuses_ambiguity_and_non_branch_heads() {
        fn git(dir: &std::path::Path, args: &[&str]) {
            let mut command = Command::new("git");
            crate::store::clear_git_env(&mut command);
            let out = command
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target/test-tmp")
            .join(format!(
                "local-ci-hub-history-refs-{}",
                std::process::id()
                    ^ (std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u32)
                        .unwrap_or(0))
            ));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "dev", "."]);
        git(
            &repo,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "seed",
            ],
        );
        git(&repo, &["branch", "main"]);
        // A detached HEAD still defaults via the local main branch.
        git(&repo, &["checkout", "-q", "--detach", "HEAD"]);
        assert_eq!(
            default_branch_ref(&repo).as_deref(),
            Ok("refs/heads/main"),
            "detached HEAD must not become the branch"
        );
        // A shorthand present locally and as a remote-tracking ref is ambiguous.
        git(&repo, &["update-ref", "refs/remotes/main", "HEAD"]);
        let error = resolve_branch_ref(&repo, "main").unwrap_err();
        assert!(error.contains("ambiguous"), "{error}");
        // A symbolic HEAD outside branch namespaces refuses by name.
        git(&repo, &["tag", "v1"]);
        git(&repo, &["symbolic-ref", "HEAD", "refs/tags/v1"]);
        let error = resolve_branch_ref(&repo, "HEAD").unwrap_err();
        assert!(error.contains("not a branch"), "{error}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn first_parent_refuses_non_branch_revs() {
        for bad in ["^main", "a..b", "main~1", "main@{1}", "-x", ""] {
            assert!(
                first_parent_history(std::path::Path::new("."), bad, 10).is_err(),
                "{bad:?} must refuse"
            );
        }
        assert!(
            first_parent_history(std::path::Path::new("."), "main", 0).is_err(),
            "zero cap must refuse"
        );
    }
}
