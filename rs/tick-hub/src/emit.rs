//! Stable `HEALTH`, `ACTION`, `NOTE`, and `ERROR` line formatting.

use indexmap::IndexMap;

use crate::text::is_whitespace;

/// Healthy freshness status.
pub const HEALTH_STATUS_OK: &str = "ok";
/// Stale freshness status.
pub const HEALTH_STATUS_STALE: &str = "stale";
/// Missing freshness status.
pub const HEALTH_STATUS_MISSING: &str = "missing";

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn needs_quote(value: &str) -> bool {
    value.is_empty()
        || value.chars().any(is_whitespace)
        || value.contains('"')
        || value.contains('\\')
}

fn fmt_value(value: &str) -> String {
    if needs_quote(value) {
        quote(value)
    } else {
        value.to_string()
    }
}

/// Format an action line, preserving field insertion order.
pub fn format_action(skill: &str, fields: &IndexMap<String, String>, title: &str) -> String {
    let mut parts = vec![format!("ACTION: {skill}")];
    for (key, value) in fields {
        parts.push(format!("{key}={}", fmt_value(value)));
    }
    if !title.is_empty() {
        parts.push(format!("title={}", quote(title)));
    }
    parts.join(" ")
}

/// Format the source header that opens each reminder's records (#609 sender-header-mandatory):
/// `[tick-hub: NAME · SCHEDULE]`. A record forwarded to an agent then says which reminder sent it
/// and how often, in the bracketed one-line form agent message headers share.
pub fn format_tick_header(name: &str, schedule: &str) -> String {
    format!("[tick-hub: {name} · {schedule}]")
}

/// A reminder's schedule as its header prints it: `every tick` for a zero cadence, else
/// `every Ns`, and `every Ns at +Ms` when a cadence offset phases it.
pub fn format_schedule(cadence_secs: i64, cadence_offset_secs: Option<i64>) -> String {
    if cadence_secs <= 0 {
        return "every tick".to_string();
    }
    match cadence_offset_secs {
        Some(offset) => format!("every {cadence_secs}s at +{offset}s"),
        None => format!("every {cadence_secs}s"),
    }
}

/// Format an informational note.
pub fn format_note(text: &str) -> String {
    format!("NOTE: {text}")
}

/// Format an error line.
pub fn format_error(text: &str) -> String {
    format!("ERROR: {text}")
}

/// Format a freshness-health line.
pub fn format_health(
    name: &str,
    status: &str,
    age_secs: Option<i64>,
    threshold_secs: i64,
    detail: &str,
) -> String {
    let age = age_secs.map_or_else(|| "NA".to_string(), |value| value.to_string());
    let escaped_detail = detail.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "HEALTH: {name} {status} age_secs={age} threshold_secs={threshold_secs} detail=\"{escaped_detail}\""
    )
}

/// Format a gate that could not determine its condition.
///
/// Deliberately built without `emit.title` or normal interpolation. A captured
/// summary may be appended as optional detail, but the gate name alone is
/// sufficient, so the line remains emittable when the gate printed nothing.
pub fn format_no_result(name: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("NO_RESULT: {name} could not determine its condition; this is not a pass")
    } else {
        format!(
            "NO_RESULT: {name} could not determine its condition; this is not a pass ({detail})"
        )
    }
}

/// Format a quiet reminder whose declared dependency has no result.
pub fn format_unevaluable(name: &str, dependencies: &[String]) -> String {
    format!(
        "NO_RESULT: {name} is unevaluable because dependency {} could not determine its condition; this is not a pass",
        dependencies.join(",")
    )
}

/// Format a gate that ran and found nothing wrong.
pub fn format_clean(name: &str) -> String {
    format!("CLEAN: {name} ran and found nothing to report")
}

/// Format a due reminder that did not run this tick (deadline or dependency skip).
///
/// Always emitted, never only in a pending report: a silently skipped check is
/// indistinguishable from a completed one. The reminder keeps its cadence, so
/// it is offered again next tick.
pub fn format_skipped(name: &str, detail: &str) -> String {
    format!("SKIPPED: {name} did not run; {detail}")
}

/// Return whether `line` is a single valid `HEALTH:`, `ACTION:`, `NOTE:`, or
/// `ERROR:` protocol record suitable for direct relay from a gate.
pub fn is_valid_protocol_record(line: &str) -> bool {
    if line.chars().any(|ch| matches!(ch, '\n' | '\r')) {
        return false;
    }
    if let Some(rest) = line.strip_prefix("HEALTH: ") {
        let mut tokens = rest.split(is_whitespace).filter(|token| !token.is_empty());
        return tokens.next().is_some() && tokens.next().is_some();
    }
    if let Some(rest) = line
        .strip_prefix("ACTION: ")
        .or_else(|| line.strip_prefix("NOTE: "))
        .or_else(|| line.strip_prefix("ERROR: "))
    {
        return !rest.trim_matches(is_whitespace).is_empty();
    }
    false
}

/// Format a reminder not evaluated because one or more required flags are off.
pub fn format_suppressed(name: &str, missing_flags: &[String]) -> String {
    let flags = if missing_flags.is_empty() {
        "(none recorded)".to_string()
    } else {
        missing_flags.join(",")
    };
    format!("SUPPRESSED: {name} did not run; required flag(s) not set: {flags}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_bare_and_quoted_fields_match_contract() {
        let fields = IndexMap::from([
            ("branch".into(), "main".into()),
            ("runs".into(), "run 1 failed".into()),
            ("empty".into(), "".into()),
            ("separator".into(), "a\u{1c}b".into()),
        ]);
        assert_eq!(
            format_action("ci-health-red", &fields, "CI on main is \"red\""),
            "ACTION: ci-health-red branch=main runs=\"run 1 failed\" empty=\"\" separator=\"a\u{1c}b\" title=\"CI on main is \\\"red\\\"\""
        );
    }

    #[test]
    fn tick_header_names_the_reminder_and_its_schedule() {
        assert_eq!(
            format_tick_header("owner_status", &format_schedule(3540, None)),
            "[tick-hub: owner_status · every 3540s]"
        );
        assert_eq!(format_schedule(0, Some(5)), "every tick");
        assert_eq!(format_schedule(86400, Some(3600)), "every 86400s at +3600s");
    }

    #[test]
    fn note_error_and_health_match_contract() {
        assert_eq!(format_note("hello world"), "NOTE: hello world");
        assert_eq!(format_error("boom"), "ERROR: boom");
        assert_eq!(
            format_health("db", "missing", None, 100, "snap"),
            "HEALTH: db missing age_secs=NA threshold_secs=100 detail=\"snap\""
        );
    }

    #[test]
    fn protocol_record_validator_accepts_only_the_four_record_kinds() {
        assert!(is_valid_protocol_record(
            "HEALTH: db ok age_secs=5 threshold_secs=60 detail=\"fine\""
        ));
        assert!(is_valid_protocol_record(
            "ACTION: pr-monitor pr=42 title=\"ready to merge\""
        ));
        assert!(is_valid_protocol_record("NOTE: all quiet"));
        assert!(is_valid_protocol_record("ERROR: backend unreachable"));

        for invalid in [
            "",
            "   ",
            "HEALTH:",
            "HEALTH: only_name",
            "ACTION:",
            "ACTION:   ",
            "NOTE:",
            "ERROR: ",
            " NOTE: indented",
            "Traceback (most recent call last):",
            "CLEAN: fake",
            "NO_RESULT: fake",
            "ACTION: a\nb",
        ] {
            assert!(
                !is_valid_protocol_record(invalid),
                "expected invalid: {invalid:?}"
            );
        }
    }
}
