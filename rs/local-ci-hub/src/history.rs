//! Branch-history questions over folded terminal rows: the newest
//! fully-green commit and the first bad commit for one cell.
//!
//! The consumer's versions of these verbs also evaluate tree
//! matches, gate-schema floors, ledger freshness and an answer
//! cache. This core deliberately does not: every report carries
//! those names in `not_evaluated`, so a narrowed answer is never
//! printed as if it were the whole question.

use crate::pyjson::PyValue;
use crate::verdict::{assess, Policy, Verdict};
use serde::Serialize;
use std::path::Path;
use std::process::Command;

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

/// First-parent history of `branch_ref`, newest first, capped at
/// `max_commits` (0 means no cap). Read-only: never fetches, so
/// the answer is about the refs this checkout already has.
pub fn first_parent_history(
    repo: &Path,
    branch_ref: &str,
    max_commits: usize,
) -> Result<Vec<String>, String> {
    if branch_ref.starts_with('-') {
        return Err(format!("branch ref {branch_ref:?} must not start with '-'"));
    }
    let mut command = Command::new("git");
    crate::store::clear_git_env(&mut command);
    command
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--first-parent"]);
    if max_commits > 0 {
        command.arg(format!("--max-count={max_commits}"));
    }
    let output = command
        .arg(branch_ref)
        .output()
        .map_err(|e| format!("git rev-list could not run in {}: {e}", repo.display()))?;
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

/// One newest-green answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewestGreenReport {
    /// Report schema version (1).
    pub schema_version: u32,
    /// `GREEN`, `FAILED` or `NOT-VALIDATED`.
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
    let mut recorded = 0_usize;
    let mut full_green = 0_usize;
    let mut failed = 0_usize;
    let mut green: Option<(usize, String)> = None;
    for (index, sha) in history.iter().enumerate() {
        let assessment = assess(rows, sha, policy);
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
    } else if recorded > 0 {
        ("FAILED", 3)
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

/// Aggregate observable outcomes for `query` on exact `commit`:
/// `Some(true)` mixed evidence flag via the returned pair
/// (any pass, any fail). A query matches a gate by its `name`,
/// or a typed cell by `test`/`name`, or by the slash-joined
/// identity `[lane/][category/]test[/mode][/backend]`.
fn cell_outcomes(rows: &[PyValue], commit: &str, query: &str) -> (bool, bool) {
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
        if row.get("commit").and_then(PyValue::as_str) != Some(commit) {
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
                note(
                    gate.get("result")
                        .and_then(PyValue::as_str)
                        .and_then(classify),
                );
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
    /// `FIRST-BAD`, `INDETERMINATE`, `FAILURE-WITHOUT-KNOWN-GOOD`,
    /// `NO-EVIDENCE` or `NO-TRANSITION`.
    pub verdict: &'static str,
    /// Process exit code: 0, 75, 3, 4 or 4 respectively.
    pub exit_code: i32,
    /// Branch ref as queried.
    pub branch: String,
    /// Cell query as given.
    pub query: String,
    /// The localized first bad commit (only for `FIRST-BAD`,
    /// and the newer endpoint for `INDETERMINATE`).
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

/// Answer the first-bad question for `query` over `history`
/// (newest first). A first bad commit is named only when the
/// immediately older branch commit is good; a wider window is
/// `INDETERMINATE` (exit 75) with a bisect probe, never a culprit.
pub fn first_bad(
    rows: &[PyValue],
    history: &[String],
    branch: &str,
    query: &str,
) -> FirstBadReport {
    // Oldest to newest, one aggregate per commit.
    let mut timeline: Vec<(String, bool, bool)> = history
        .iter()
        .rev()
        .map(|sha| {
            let (pass, fail) = cell_outcomes(rows, sha, query);
            (sha.clone(), pass, fail)
        })
        .collect();
    timeline.retain(|(_, pass, fail)| *pass || *fail);
    let recorded = timeline.len();
    let base =
        |verdict, exit_code, first_bad_sha, last_good_sha, between, mixed, probe| FirstBadReport {
            schema_version: HISTORY_REPORT_SCHEMA,
            verdict,
            exit_code,
            branch: branch.to_owned(),
            query: query.to_owned(),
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
    let Some(bad_pos) = timeline.iter().position(|(_, _, fail)| *fail) else {
        return base("NO-TRANSITION", 4, None, None, 0, false, None);
    };
    let (bad_sha, bad_pass, _) = timeline[bad_pos].clone();
    let mixed = bad_pass;
    let Some(good_pos) = timeline[..bad_pos]
        .iter()
        .rposition(|(_, pass, fail)| *pass && !*fail)
    else {
        return base(
            "FAILURE-WITHOUT-KNOWN-GOOD",
            3,
            Some(bad_sha),
            None,
            0,
            mixed,
            None,
        );
    };
    let good_sha = timeline[good_pos].0.clone();
    // Adjacency is about branch commits, not recorded runs:
    // count unrecorded commits between the two endpoints too.
    let good_index = history.iter().position(|sha| sha == &good_sha).unwrap_or(0);
    let bad_index = history.iter().position(|sha| sha == &bad_sha).unwrap_or(0);
    let between = good_index.abs_diff(bad_index).saturating_sub(1);
    if between == 0 {
        base(
            "FIRST-BAD",
            0,
            Some(bad_sha),
            Some(good_sha),
            0,
            mixed,
            None,
        )
    } else {
        let lo = good_index.min(bad_index);
        let hi = good_index.max(bad_index);
        let probe = history.get((lo + hi) / 2).cloned();
        base(
            "INDETERMINATE",
            75,
            Some(bad_sha),
            Some(good_sha),
            between,
            mixed,
            probe,
        )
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
    fn first_bad_localizes_adjacent_transition() {
        let rows = vec![
            with_gate(row(&sha(1), "pass"), "cell-a", "pass"),
            with_gate(row(&sha(2), "fail"), "cell-a", "fail"),
        ];
        let report = first_bad(&rows, &history(), "main", "cell-a");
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
        let report = first_bad(&rows, &history(), "main", "cell-a");
        assert_eq!(report.verdict, "INDETERMINATE");
        assert_eq!(report.exit_code(), 75);
        assert_eq!(report.commits_between, 2);
        assert!(report.bisect_probe.is_some());
    }

    #[test]
    fn first_bad_failure_without_good_and_no_evidence() {
        let rows = vec![with_gate(row(&sha(2), "fail"), "cell-a", "fail")];
        let report = first_bad(&rows, &history(), "main", "cell-a");
        assert_eq!(report.verdict, "FAILURE-WITHOUT-KNOWN-GOOD");
        assert_eq!(report.exit_code(), 3);
        let empty = first_bad(&[], &history(), "main", "cell-a");
        assert_eq!(empty.verdict, "NO-EVIDENCE");
        assert_eq!(empty.exit_code(), 4);
        let passing = first_bad(
            &[with_gate(row(&sha(1), "pass"), "cell-a", "pass")],
            &history(),
            "main",
            "cell-a",
        );
        assert_eq!(passing.verdict, "NO-TRANSITION");
        assert_eq!(passing.exit_code(), 4);
    }
}
