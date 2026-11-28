//! Per-commit verdict labels over raw `run.result` envelopes: the
//! mirror of the authority's commit-verdict classification.
//!
//! This is a labelling surface, not the qualifying predicate: it
//! answers what the ledger *says* about a commit, scoped by what
//! each row declares about itself. A targeted run must never read
//! as a validation pass, and a row that declares no scope must not
//! silently count as whole either — unknown scope outranks targeted
//! so the gap stays visible. Callers that accept point-fix evidence
//! accept [`CommitVerdict::TargetedOnly`] explicitly, never
//! [`CommitVerdict::ScopeUndeclared`]; neither reads as PASS.

use crate::pyjson::PyValue;
use std::collections::BTreeSet;

/// What one row declares about its own scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// At least one of `profile`/`selection_mode` is present and
    /// every present one is exactly `"full"`.
    Whole,
    /// A present field is anything other than `"full"`.
    Targeted,
    /// Neither field is present in either consulted shape.
    Undeclared,
}

/// Declared scope of one envelope row.
///
/// Both shapes are consulted for each field, key-outer: the restored
/// `legacy_row` object (when it is an object) and the top-level row,
/// checking `profile` before `selection_mode`. A field is present
/// when its value is not JSON `null` (and not absent); any present
/// value other than the exact string `"full"` — including non-string
/// values — makes the row targeted at once.
pub fn scope_of(row: &PyValue) -> Scope {
    let legacy = match row.get("legacy_row") {
        Some(value) if value.is_object() => Some(value.clone()),
        _ => None,
    };
    let mut any_present = false;
    for key in ["profile", "selection_mode"] {
        for source in [legacy.as_ref(), Some(row)] {
            let Some(source) = source else { continue };
            let Some(value) = source.get(key) else {
                continue;
            };
            if matches!(value, PyValue::Null) {
                continue;
            }
            any_present = true;
            if value.as_str() != Some("full") {
                return Scope::Targeted;
            }
        }
    }
    if any_present {
        Scope::Whole
    } else {
        Scope::Undeclared
    }
}

/// One commit's verdict label over its result rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitVerdict {
    /// Every row passed and at least one row is whole.
    Pass,
    /// Some row's outcome is not exactly `"pass"`.
    Fail,
    /// No rows for the commit.
    NoVerdict,
    /// Every row passed, none whole, and at least one undeclared.
    ScopeUndeclared,
    /// Every row passed and every row is targeted.
    TargetedOnly,
}

impl CommitVerdict {
    /// The label as printed, mirror-exact.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::NoVerdict => "NO-VERDICT",
            Self::ScopeUndeclared => "SCOPE-UNDECLARED",
            Self::TargetedOnly => "TARGETED-ONLY",
        }
    }

    /// Process exit code for this verdict.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Pass => 0,
            Self::Fail => 1,
            Self::NoVerdict => 3,
            Self::TargetedOnly => 4,
            Self::ScopeUndeclared => 5,
        }
    }

    /// Cross-commit precedence rank (higher wins):
    /// NO-VERDICT > FAIL > SCOPE-UNDECLARED > TARGETED-ONLY > PASS.
    pub fn rank(self) -> u8 {
        match self {
            Self::Pass => 0,
            Self::TargetedOnly => 1,
            Self::ScopeUndeclared => 2,
            Self::Fail => 3,
            Self::NoVerdict => 4,
        }
    }
}

/// Scope tallies over one commit's rows, for the detail segment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopeTally {
    /// Rows seen.
    pub rows: usize,
    /// Whole rows.
    pub whole: usize,
    /// Targeted rows.
    pub targeted: usize,
    /// Undeclared rows.
    pub undeclared: usize,
}

/// Tally the scopes of `rows`.
pub fn tally(rows: &[PyValue]) -> ScopeTally {
    let mut tally = ScopeTally {
        rows: rows.len(),
        ..ScopeTally::default()
    };
    for row in rows {
        match scope_of(row) {
            Scope::Whole => tally.whole += 1,
            Scope::Targeted => tally.targeted += 1,
            Scope::Undeclared => tally.undeclared += 1,
        }
    }
    tally
}

/// Classify one commit's result envelopes.
///
/// Empty input is [`CommitVerdict::NoVerdict`]; any envelope whose
/// `outcome` is not exactly `"pass"` (missing and unrecognised
/// values included) makes [`CommitVerdict::Fail`] — scope never
/// hides a failure. Otherwise whole outranks undeclared, which
/// outranks targeted.
pub fn classify(rows: &[PyValue]) -> CommitVerdict {
    if rows.is_empty() {
        return CommitVerdict::NoVerdict;
    }
    if rows
        .iter()
        .any(|row| row.get("outcome").and_then(PyValue::as_str) != Some("pass"))
    {
        return CommitVerdict::Fail;
    }
    let tally = tally(rows);
    if tally.whole > 0 {
        CommitVerdict::Pass
    } else if tally.undeclared > 0 {
        CommitVerdict::ScopeUndeclared
    } else {
        CommitVerdict::TargetedOnly
    }
}

/// Sorted distinct stringified outcome values for the detail line.
pub fn outcome_summary(rows: &[PyValue]) -> String {
    let outcomes: BTreeSet<String> = rows
        .iter()
        .map(|row| match row.get("outcome") {
            Some(PyValue::Str(text)) => text.clone(),
            Some(other) => crate::pyjson::dumps_sorted(other),
            None => "null".to_owned(),
        })
        .collect();
    outcomes.into_iter().collect::<Vec<_>>().join(",")
}

/// Earliest stringified finished/emitted timestamp among `rows`, or
/// the not-recorded marker when none is present.
pub fn first_timestamp(rows: &[PyValue]) -> String {
    let mut earliest: Option<String> = None;
    for row in rows {
        for key in ["finished_at", "emitted_at"] {
            if let Some(text) = row.get(key).and_then(PyValue::as_str) {
                if !text.is_empty() {
                    let text = text.to_owned();
                    if earliest.as_deref().is_none_or(|e| text.as_str() < e) {
                        earliest = Some(text);
                    }
                    break;
                }
            }
        }
        if let Some(legacy) = row.get("legacy_row") {
            if legacy.is_object() {
                if let Some(text) = legacy.get("finished_at").and_then(PyValue::as_str) {
                    if !text.is_empty() {
                        let text = text.to_owned();
                        if earliest.as_deref().is_none_or(|e| text.as_str() < e) {
                            earliest = Some(text);
                        }
                    }
                }
            }
        }
    }
    earliest.unwrap_or_else(|| "not-recorded".to_owned())
}

/// The detail segment appended when rows exist:
/// `rows=N whole=X targeted=Y undeclared=Z outcome=<...> first=<...>`.
pub fn detail(rows: &[PyValue]) -> String {
    let tally = tally(rows);
    format!(
        "rows={} whole={} targeted={} undeclared={} outcome={} first={}",
        tally.rows,
        tally.whole,
        tally.targeted,
        tally.undeclared,
        outcome_summary(rows),
        first_timestamp(rows)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> PyValue {
        PyValue::Str(text.to_owned())
    }

    fn envelope(pairs: Vec<(&str, PyValue)>) -> PyValue {
        let mut base = vec![
            ("event_type".to_owned(), s("run.result")),
            ("outcome".to_owned(), s("pass")),
            ("commit".to_owned(), s("c".repeat(40).as_str())),
        ];
        base.extend(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)));
        PyValue::Object(base)
    }

    fn legacy(pairs: Vec<(&str, PyValue)>) -> PyValue {
        let inner = PyValue::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
        envelope(vec![("legacy_row", inner)])
    }

    #[test]
    fn empty_is_no_verdict() {
        assert_eq!(classify(&[]), CommitVerdict::NoVerdict);
        assert_eq!(CommitVerdict::NoVerdict.exit_code(), 3);
    }

    #[test]
    fn whole_pass_and_single_full_field() {
        // profile "full" alone is whole; selection "full" alone too.
        assert_eq!(
            classify(&[legacy(vec![("profile", s("full"))])]),
            CommitVerdict::Pass
        );
        assert_eq!(
            classify(&[legacy(vec![("selection_mode", s("full"))])]),
            CommitVerdict::Pass
        );
        assert_eq!(
            classify(&[envelope(vec![("profile", s("full"))])]),
            CommitVerdict::Pass
        );
    }

    #[test]
    fn any_non_pass_is_fail_regardless_of_scope() {
        let whole_fail = {
            let mut row = legacy(vec![("profile", s("full"))]);
            if let PyValue::Object(pairs) = &mut row {
                pairs.retain(|(k, _)| k != "outcome");
                pairs.push(("outcome".to_owned(), s("fail")));
            }
            row
        };
        let targeted_pass = legacy(vec![("selection_mode", s("only"))]);
        assert_eq!(classify(&[targeted_pass, whole_fail]), CommitVerdict::Fail);
        // Unrecognised and missing outcomes are failures too.
        let weird = {
            let mut row = legacy(vec![("profile", s("full"))]);
            if let PyValue::Object(pairs) = &mut row {
                pairs.retain(|(k, _)| k != "outcome");
                pairs.push(("outcome".to_owned(), s("incomplete")));
            }
            row
        };
        assert_eq!(classify(&[weird]), CommitVerdict::Fail);
        let missing = {
            let mut row = legacy(vec![("profile", s("full"))]);
            if let PyValue::Object(pairs) = &mut row {
                pairs.retain(|(k, _)| k != "outcome");
            }
            row
        };
        assert_eq!(classify(&[missing]), CommitVerdict::Fail);
    }

    #[test]
    fn targeted_never_reads_pass() {
        // The refuse-PASS cases: legacy targeted, selective selection
        // alone, non-full profile alone at top level.
        assert_eq!(
            classify(&[legacy(vec![
                ("profile", s("only-portable")),
                ("selection_mode", s("only")),
            ])]),
            CommitVerdict::TargetedOnly
        );
        assert_eq!(
            classify(&[legacy(vec![("selection_mode", s("only"))])]),
            CommitVerdict::TargetedOnly
        );
        assert_eq!(
            classify(&[envelope(vec![("profile", s("subset"))])]),
            CommitVerdict::TargetedOnly
        );
        assert_eq!(CommitVerdict::TargetedOnly.exit_code(), 4);
    }

    #[test]
    fn undeclared_outranks_targeted_and_whole_outranks_both() {
        assert_eq!(
            classify(&[envelope(vec![])]),
            CommitVerdict::ScopeUndeclared
        );
        // Explicit nulls are absence, not declarations.
        assert_eq!(
            classify(&[legacy(vec![
                ("profile", PyValue::Null),
                ("selection_mode", PyValue::Null),
            ])]),
            CommitVerdict::ScopeUndeclared
        );
        let targeted = legacy(vec![("selection_mode", s("only"))]);
        let undeclared = envelope(vec![]);
        assert_eq!(
            classify(&[targeted.clone(), undeclared.clone()]),
            CommitVerdict::ScopeUndeclared
        );
        let whole = legacy(vec![("profile", s("full"))]);
        assert_eq!(
            classify(&[targeted, undeclared, whole]),
            CommitVerdict::Pass
        );
        assert_eq!(CommitVerdict::ScopeUndeclared.exit_code(), 5);
    }

    #[test]
    fn non_string_scope_value_is_targeted() {
        assert_eq!(
            scope_of(&legacy(vec![("profile", PyValue::Int("1".into()))])),
            Scope::Targeted
        );
        assert_eq!(
            scope_of(&legacy(vec![("selection_mode", s("FULL"))])),
            Scope::Targeted
        );
        // A non-object legacy container is ignored entirely.
        let row = envelope(vec![("legacy_row", s("junk")), ("profile", s("full"))]);
        assert_eq!(scope_of(&row), Scope::Whole);
    }

    #[test]
    fn rank_and_exit_mapping() {
        let order = [
            CommitVerdict::Pass,
            CommitVerdict::TargetedOnly,
            CommitVerdict::ScopeUndeclared,
            CommitVerdict::Fail,
            CommitVerdict::NoVerdict,
        ];
        for pair in order.windows(2) {
            assert!(pair[0].rank() < pair[1].rank());
        }
        assert_eq!(CommitVerdict::Pass.exit_code(), 0);
        assert_eq!(CommitVerdict::Fail.exit_code(), 1);
    }

    #[test]
    fn detail_counts_and_summarises() {
        let rows = vec![
            legacy(vec![
                ("profile", s("full")),
                ("finished_at", s("2026-11-02T00:00:00Z")),
            ]),
            legacy(vec![
                ("selection_mode", s("only")),
                ("finished_at", s("2026-11-01T00:00:00Z")),
            ]),
        ];
        let text = detail(&rows);
        assert!(
            text.starts_with("rows=2 whole=1 targeted=1 undeclared=0"),
            "{text}"
        );
        assert!(text.contains("outcome=pass"), "{text}");
        assert!(text.contains("first=2026-11-01T00:00:00Z"), "{text}");
    }
}
