//! Branch-history questions over folded terminal rows: the newest
//! fully-green commit and the first bad commit for one cell.
//!
//! The consumer's versions of these verbs also evaluate tree
//! matches, gate-schema floors, ledger freshness and an answer
//! cache. This core deliberately does not: every report carries
//! those names in `not_evaluated`, so a narrowed answer is never
//! printed as if it were the whole question.

use crate::pyjson::PyValue;
use crate::verdict::{assess, counted, disposition, gate_is_red, Disposition, Policy, Verdict};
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
        vec![String::from_utf8_lossy(&output.stdout).trim().to_owned()]
    } else if branch_ref.starts_with("refs/heads/") || branch_ref.starts_with("refs/remotes/") {
        vec![branch_ref.to_owned()]
    } else {
        vec![
            format!("refs/heads/{branch_ref}"),
            format!("refs/remotes/{branch_ref}"),
        ]
    };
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
            return Ok(candidate);
        }
    }
    Err(format!(
        "branch ref {branch_ref:?} does not resolve to an existing branch in {}",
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
        let commit_rows: Vec<PyValue> = grouped
            .get(sha.as_str())
            .map(|items| items.iter().map(|row| (*row).clone()).collect())
            .unwrap_or_default();
        let assessment = assess(&commit_rows, sha, policy);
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

/// Aggregate observable outcomes for `query` over one commit's
/// rows as an (any pass, any fail) pair. Only rows the qualifying
/// predicate would count and classify as Qualifying or Failed
/// bear cell evidence: other repositories' rows, dirty or
/// unanchored rows, truncated/needs-rerun rows and environment
/// faults are withheld exactly as `assess` withholds them. A
/// query matches a gate by its `name` (redness by the predicate's
/// own `gate_is_red`), or a typed cell by `test`/`name`, or by
/// the slash-joined identity `[lane/][category/]test[/mode][/backend]`.
fn cell_outcomes(rows: &[&PyValue], commit: &str, query: &str, policy: &Policy) -> (bool, bool) {
    fn classify(text: &str) -> Option<CellOutcome> {
        match text.to_ascii_lowercase().as_str() {
            "pass" | "passed" | "ok" | "success" | "compared-and-matched" | "matched" => {
                Some(CellOutcome::Pass)
            }
            "fail" | "failed" | "failure" | "timeout" | "mismatch" | "mismatched" | "error" => {
                Some(CellOutcome::Fail)
            }
            _ => None,
        }
    }
    let mut any_pass = false;
    let mut any_fail = false;
    let mut note = |outcome: Option<CellOutcome>| match outcome {
        Some(CellOutcome::Pass) => any_pass = true,
        Some(CellOutcome::Fail) => any_fail = true,
        None => {}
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
        if let Some(PyValue::Array(gates)) = row.get("gates") {
            for gate in gates {
                if gate.get("name").and_then(PyValue::as_str) != Some(query) {
                    continue;
                }
                if matches!(gate.get("aborted"), Some(PyValue::Bool(true))) {
                    continue;
                }
                if gate_is_red(gate) {
                    note(Some(CellOutcome::Fail));
                    continue;
                }
                let text = match gate.get("result") {
                    Some(value) if value.truthy() => value.as_str().unwrap_or(""),
                    _ => gate.get("kind").and_then(PyValue::as_str).unwrap_or(""),
                };
                if let Some(CellOutcome::Pass) = classify(text) {
                    note(Some(CellOutcome::Pass));
                }
            }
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
            let field = |key: &str| cell.get(key).and_then(PyValue::as_str).unwrap_or("");
            let joined = ["lane", "category", "test", "mode", "backend"]
                .iter()
                .map(|key| field(key))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            if field("test") != query && field("name") != query && joined != query {
                continue;
            }
            for key in ["result", "outcome", "status", "state"] {
                if let Some(outcome) = cell.get(key).and_then(PyValue::as_str).and_then(classify) {
                    note(Some(outcome));
                    break;
                }
            }
        }
    }
    (any_pass, any_fail)
}

/// One first-bad answer for one named cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FirstBadReport {
    /// Report schema version (1).
    pub schema_version: u32,
    /// `FIRST-BAD`, `INDETERMINATE`, `FLAKY`,
    /// `FAILURE-WITHOUT-KNOWN-GOOD`, `TIP-GREEN` or `NO-EVIDENCE`.
    pub verdict: &'static str,
    /// Process exit code: 0, 75, 75, 3, 4 or 4 respectively.
    /// Here 75 means indeterminate/flaky evidence (rerun to
    /// localize), reused from the could-not-run class.
    pub exit_code: i32,
    /// Branch ref as queried.
    pub branch: String,
    /// Cell query as given.
    pub query: String,
    /// Whether the branch tip commit itself has a cell record.
    pub branch_tip_recorded: bool,
    /// The localized first bad commit (only for `FIRST-BAD`;
    /// the newer failing endpoint for `INDETERMINATE`/`FLAKY`).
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
    let grouped = rows_by_commit(rows);
    // Oldest to newest, one class per recorded commit.
    let mut timeline: Vec<(String, CellClass)> = Vec::new();
    for sha in history.iter().rev() {
        let commit_rows: Vec<&PyValue> = grouped.get(sha.as_str()).cloned().unwrap_or_default();
        let class = match cell_outcomes(&commit_rows, sha, query, policy) {
            (true, true) => Some(CellClass::Flaky),
            (true, false) => Some(CellClass::Good),
            (false, true) => Some(CellClass::Bad),
            (false, false) => None,
        };
        if let Some(class) = class {
            timeline.push((sha.clone(), class));
        }
    }
    let recorded = timeline.len();
    let tip_recorded = history
        .first()
        .is_some_and(|tip| timeline.iter().any(|(sha, _)| sha == tip));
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
        |verdict, exit_code, first_bad_sha, last_good_sha, between, mixed, probe| FirstBadReport {
            schema_version: HISTORY_REPORT_SCHEMA,
            verdict,
            exit_code,
            branch: branch.to_owned(),
            query: query.to_owned(),
            branch_tip_recorded: tip_recorded,
            first_bad_sha,
            last_good_sha,
            commits_with_cell_record: recorded,
            commits_between: between,
            first_bad_commit_has_mixed_outcomes: mixed,
            bisect_probe: probe,
            not_evaluated: NEWEST_GREEN_NOT_EVALUATED.to_vec(),
        };
    if recorded == 0 {
        return base("NO-EVIDENCE", 4, None, None, 0, false, None);
    }
    let last_good_before = |timeline: &[(String, CellClass)], end: usize| {
        timeline[..end]
            .iter()
            .rev()
            .find(|(_, class)| *class == CellClass::Good)
            .map(|(sha, _)| sha.clone())
    };
    let (latest_sha, latest_class) = timeline[timeline.len() - 1].clone();
    match latest_class {
        CellClass::Good => base("TIP-GREEN", 4, None, Some(latest_sha), 0, false, None),
        CellClass::Flaky => {
            let good = last_good_before(&timeline, timeline.len() - 1);
            let (between, probe) = good
                .as_deref()
                .map(|good| between_of(good, &latest_sha))
                .unwrap_or((0, None));
            base("FLAKY", 75, Some(latest_sha), good, between, true, probe)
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
                let (between, probe) = good
                    .as_deref()
                    .map(|good| between_of(good, &flaky_sha))
                    .unwrap_or((0, None));
                return base("FLAKY", 75, Some(flaky_sha), good, between, true, probe);
            }
            let bad_sha = timeline[start].0.clone();
            let Some(good_sha) = last_good_before(&timeline, start) else {
                return base(
                    "FAILURE-WITHOUT-KNOWN-GOOD",
                    3,
                    Some(bad_sha),
                    None,
                    0,
                    false,
                    None,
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
