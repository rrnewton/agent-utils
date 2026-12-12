//! Counts-only model token usage at parity with `py/wrkviz/usage_query.py`.
//!
//! Reads only turn metadata (team, provider, model, timestamps, the four stored
//! counters). It never reads event text or transcript content, so the output is safe
//! to paste into reports: group keys and integer counts only, with named gaps.

use crate::json::{dump_canonical, dump_oneline};
use crate::pipeline::load_archived_team;
use crate::team_data::{TeamData, TurnUsage};
use chrono::{NaiveDate, TimeZone};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// Group label for usage-bearing turns whose source named no model.
pub const NO_MODEL: &str = "(no model recorded)";

const BY_FIELDS: [&str; 3] = ["team", "model", "day"];

/// One summed group.
#[derive(Clone, Debug)]
pub struct UsageGroup {
    /// Group key values, in `by` order.
    pub key: Vec<String>,
    /// Turns in the group.
    pub turns: i64,
    /// Summed counters.
    pub usage: TurnUsage,
}

/// A named reason some turns carry no counters.
#[derive(Clone, Debug)]
pub struct UsageGap {
    /// Gap name.
    pub name: String,
    /// Turns covered.
    pub turns: i64,
}

/// The full counts-only answer.
#[derive(Clone, Debug)]
pub struct UsageReport {
    /// Grouping fields.
    pub by: Vec<String>,
    /// First included day.
    pub since: Option<NaiveDate>,
    /// First excluded day.
    pub until: Option<NaiveDate>,
    /// Summed groups.
    pub groups: Vec<UsageGroup>,
    /// Teams read.
    pub teams_read: i64,
    /// Distinct sessions read.
    pub sessions_read: i64,
    /// Sessions with no usage-bearing turn in the window.
    pub sessions_without_usage: i64,
    /// Turns read (after the window).
    pub turns_read: i64,
    /// Turns with counters.
    pub turns_with_usage: i64,
    /// Named gaps.
    pub gaps: Vec<UsageGap>,
}

impl UsageReport {
    /// The report as a JSON-compatible object, as the Python edition emits it.
    pub fn to_mapping(&self) -> Value {
        let mut out = Map::new();
        out.insert("schema_version".into(), 1.into());
        out.insert("command".into(), "usage".into());
        out.insert(
            "by".into(),
            Value::Array(self.by.iter().map(|f| Value::String(f.clone())).collect()),
        );
        out.insert(
            "since".into(),
            self.since
                .map_or(Value::Null, |d| Value::String(d.to_string())),
        );
        out.insert(
            "until".into(),
            self.until
                .map_or(Value::Null, |d| Value::String(d.to_string())),
        );
        out.insert(
            "total_definition".into(),
            "total = input + output + cache_read + cache_creation".into(),
        );
        out.insert(
            "uncached_definition".into(),
            "uncached = input + output".into(),
        );
        let mut groups = Vec::new();
        for group in &self.groups {
            let mut item = Map::new();
            for (field, value) in self.by.iter().zip(group.key.iter()) {
                item.insert(field.clone(), Value::String(value.clone()));
            }
            item.insert("turns".into(), group.turns.into());
            item.insert("input_tokens".into(), group.usage.input_tokens.into());
            item.insert("output_tokens".into(), group.usage.output_tokens.into());
            item.insert(
                "cache_read_tokens".into(),
                group.usage.cache_read_tokens.into(),
            );
            item.insert(
                "cache_creation_tokens".into(),
                group.usage.cache_creation_tokens.into(),
            );
            item.insert("total_tokens".into(), group.usage.total_tokens().into());
            item.insert(
                "uncached_tokens".into(),
                group.usage.uncached_tokens().into(),
            );
            groups.push(Value::Object(item));
        }
        out.insert("groups".into(), Value::Array(groups));
        let mut coverage = Map::new();
        coverage.insert("teams_read".into(), self.teams_read.into());
        coverage.insert("sessions_read".into(), self.sessions_read.into());
        coverage.insert(
            "sessions_without_usage".into(),
            self.sessions_without_usage.into(),
        );
        coverage.insert("turns_read".into(), self.turns_read.into());
        coverage.insert("turns_with_usage".into(), self.turns_with_usage.into());
        coverage.insert(
            "turns_without_usage".into(),
            (self.turns_read - self.turns_with_usage).into(),
        );
        coverage.insert(
            "gaps".into(),
            Value::Array(
                self.gaps
                    .iter()
                    .map(|gap| {
                        let mut item = Map::new();
                        item.insert("name".into(), Value::String(gap.name.clone()));
                        item.insert("turns".into(), gap.turns.into());
                        Value::Object(item)
                    })
                    .collect(),
            ),
        );
        out.insert("coverage".into(), Value::Object(coverage));
        Value::Object(out)
    }
}

/// Validate a `--by` list, as `parse_by` does in the Python edition.
pub fn parse_by(value: &str) -> Result<Vec<String>, String> {
    let fields: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    if fields.is_empty() {
        return Err("--by must name at least one of team, model, day".to_string());
    }
    let unknown: Vec<&String> = fields
        .iter()
        .filter(|field| !BY_FIELDS.contains(&field.as_str()))
        .collect();
    if !unknown.is_empty() {
        let names: Vec<&str> = unknown.iter().map(|item| item.as_str()).collect();
        return Err(format!("--by names unknown field(s): {}", names.join(", ")));
    }
    let unique: BTreeSet<&String> = fields.iter().collect();
    if unique.len() != fields.len() {
        return Err("--by names a field twice".to_string());
    }
    Ok(fields)
}

fn turn_day(team: &TeamData, started_at_ms: i64) -> Result<NaiveDate, String> {
    let tz: chrono_tz::Tz = team
        .display_timezone
        .parse()
        .map_err(|_| format!("unknown display timezone {}", team.display_timezone))?;
    let stamp = tz
        .timestamp_millis_opt(started_at_ms)
        .single()
        .ok_or_else(|| "turn timestamp is not representable".to_string())?;
    Ok(stamp.date_naive())
}

fn commas(value: i64) -> String {
    let text = value.to_string();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    format!("{sign}{out}")
}

/// Sum stored turn counters in `root`, as `archive_usage` does in Python.
pub fn archive_usage(
    root: &Path,
    teams: &[String],
    by: &[String],
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
) -> Result<UsageReport, String> {
    let slugs: Vec<String> = if teams.is_empty() {
        crate::build_store::ingested_team_slugs(root)?
    } else {
        teams.to_vec()
    };
    if slugs.is_empty() {
        return Err(format!("no ingested teams found in {}", root.display()));
    }
    if slugs.iter().collect::<BTreeSet<_>>().len() != slugs.len() {
        return Err("usage query team selection contains duplicates".to_string());
    }
    let mut totals: BTreeMap<Vec<String>, (i64, TurnUsage)> = BTreeMap::new();
    let mut sessions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut sessions_with_usage: BTreeSet<(String, String)> = BTreeSet::new();
    let mut turns_read: i64 = 0;
    let mut turns_with_usage: i64 = 0;
    let mut gap_turns: HashMap<String, i64> = HashMap::new();
    for slug in &slugs {
        let team = load_archived_team(root, slug)?;
        for turn in &team.turns {
            let day = turn_day(&team, turn.started_at_ms)?;
            if since.is_some_and(|first| day < first) || until.is_some_and(|end| day >= end) {
                continue;
            }
            turns_read += 1;
            let session = (team.team_slug.clone(), turn.thread_id.clone());
            sessions.insert(session.clone());
            let Some(usage) = turn.usage else {
                let gap = if team.usage_counters_recorded
                    || matches!(team.provider.as_str(), "orc" | "claude-history")
                {
                    format!("{}-no-usage-fields", team.provider)
                } else {
                    "pre-usage-archive".to_string()
                };
                *gap_turns.entry(gap).or_insert(0) += 1;
                continue;
            };
            turns_with_usage += 1;
            sessions_with_usage.insert(session);
            let mut values: HashMap<&str, String> = HashMap::new();
            values.insert("team", team.team_slug.clone());
            values.insert(
                "model",
                turn.model.clone().unwrap_or_else(|| NO_MODEL.to_string()),
            );
            values.insert("day", day.to_string());
            let key: Vec<String> = by
                .iter()
                .map(|field| values.get(field.as_str()).cloned().unwrap_or_default())
                .collect();
            let entry = totals.entry(key).or_insert((0, TurnUsage::default()));
            entry.0 += 1;
            entry.1 = entry.1.add(&usage);
        }
    }
    let groups = totals
        .into_iter()
        .map(|(key, (turns, usage))| UsageGroup { key, turns, usage })
        .collect();
    let mut gaps: Vec<UsageGap> = gap_turns
        .into_iter()
        .map(|(name, turns)| UsageGap { name, turns })
        .collect();
    gaps.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(UsageReport {
        by: by.to_vec(),
        since,
        until,
        groups,
        teams_read: slugs.len() as i64,
        sessions_read: sessions.len() as i64,
        sessions_without_usage: sessions.difference(&sessions_with_usage).count() as i64,
        turns_read,
        turns_with_usage,
        gaps,
    })
}

fn title(field: &str) -> String {
    let mut chars = field.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// Render a usage report, as `format_usage` does in the Python edition.
pub fn format_usage(report: &UsageReport, format: &str) -> Result<String, String> {
    match format {
        "json" => Ok(dump_canonical(&report.to_mapping())),
        "jsonl" => Ok(format!("{}\n", dump_oneline(&report.to_mapping()))),
        "markdown" => {
            let headers: Vec<String> = report
                .by
                .iter()
                .map(|field| title(field))
                .chain(
                    [
                        "Turns",
                        "Input",
                        "Output",
                        "Cache read",
                        "Cache creation",
                        "Total",
                        "Uncached",
                    ]
                    .iter()
                    .map(|item| item.to_string()),
                )
                .collect();
            let mut lines = vec![
                "# Model token usage (counts only)".to_string(),
                String::new(),
                format!(
                    "Grouped by: {}. total = input + output + cache_read + cache_creation (tokens processed); uncached = input + output.",
                    report.by.join(", ")
                ),
                String::new(),
                format!("| {} |", headers.join(" | ")),
                format!(
                    "| {} |",
                    std::iter::once("---".to_string())
                        .chain(headers.iter().skip(1).map(|_| "---:".to_string()))
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
            ];
            for group in &report.groups {
                let mut row: Vec<String> = group.key.clone();
                row.extend([
                    commas(group.turns),
                    commas(group.usage.input_tokens),
                    commas(group.usage.output_tokens),
                    commas(group.usage.cache_read_tokens),
                    commas(group.usage.cache_creation_tokens),
                    commas(group.usage.total_tokens()),
                    commas(group.usage.uncached_tokens()),
                ]);
                lines.push(format!("| {} |", row.join(" | ")));
            }
            lines.extend([
                String::new(),
                "## Coverage".to_string(),
                String::new(),
                format!("- Teams read: {}", commas(report.teams_read)),
                format!("- Sessions read: {}", commas(report.sessions_read)),
                format!(
                    "- Sessions without usage: {}",
                    commas(report.sessions_without_usage)
                ),
                format!("- Turns read: {}", commas(report.turns_read)),
                format!("- Turns with usage: {}", commas(report.turns_with_usage)),
                format!(
                    "- Turns without usage: {}",
                    commas(report.turns_read - report.turns_with_usage)
                ),
            ]);
            for gap in &report.gaps {
                lines.push(format!("- Gap: {} ({} turns)", gap.name, commas(gap.turns)));
            }
            Ok(format!("{}\n", lines.join("\n")))
        }
        "text" => {
            let since = report
                .since
                .map_or_else(|| "project start".to_string(), |day| day.to_string());
            let until = report
                .until
                .map_or_else(|| "project end".to_string(), |day| day.to_string());
            let mut lines = vec![
                "Model token usage (counts only)".to_string(),
                format!(
                    "Grouped by: {}; window: {} .. {} (until exclusive)",
                    report.by.join(","),
                    since,
                    until
                ),
                "total = input + output + cache_read + cache_creation (tokens processed); uncached = input + output".to_string(),
                String::new(),
            ];
            let mut header: Vec<String> = report.by.iter().map(|field| title(field)).collect();
            header.extend(
                [
                    "Turns",
                    "Input",
                    "Output",
                    "Cache read",
                    "Cache creation",
                    "Total",
                    "Uncached",
                ]
                .iter()
                .map(|item| item.to_string()),
            );
            lines.push(header.join("  "));
            for group in &report.groups {
                let mut row: Vec<String> = group.key.clone();
                row.extend([
                    commas(group.turns),
                    commas(group.usage.input_tokens),
                    commas(group.usage.output_tokens),
                    commas(group.usage.cache_read_tokens),
                    commas(group.usage.cache_creation_tokens),
                    commas(group.usage.total_tokens()),
                    commas(group.usage.uncached_tokens()),
                ]);
                lines.push(row.join("  "));
            }
            lines.extend([
                String::new(),
                "Coverage".to_string(),
                format!("Teams read: {}", commas(report.teams_read)),
                format!("Sessions read: {}", commas(report.sessions_read)),
                format!(
                    "Sessions without usage: {}",
                    commas(report.sessions_without_usage)
                ),
                format!("Turns read: {}", commas(report.turns_read)),
                format!("Turns with usage: {}", commas(report.turns_with_usage)),
                format!(
                    "Turns without usage: {}",
                    commas(report.turns_read - report.turns_with_usage)
                ),
            ]);
            for gap in &report.gaps {
                lines.push(format!("Gap: {} ({} turns)", gap.name, commas(gap.turns)));
            }
            Ok(format!("{}\n", lines.join("\n")))
        }
        other => Err(format!("unsupported query output format {other:?}")),
    }
}
