//! Append-only JSONL tick run log and `history` rendering.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use serde_json::{Map, Value};

use crate::cadence::INTERNAL_STATE_PREFIX;

/// Default run-log path, relative to the current directory.
pub const DEFAULT_RUN_LOG: &str = ".tick-hub/runs.jsonl";
/// Environment variable overriding the run-log path.
pub const RUN_LOG_ENV: &str = "TICK_HUB_RUN_LOG";
/// Default history lookback window in hours.
pub const DEFAULT_HISTORY_HOURS: i64 = 24;
/// Default maximum number of recent runs listed by `history`.
pub const DEFAULT_HISTORY_LIMIT: usize = 20;

/// One recorded tick invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TickRunRecord {
    /// Unix epoch seconds of the tick.
    pub epoch: i64,
    /// `"flush"` or `"dry-run"`.
    pub mode: String,
    /// Optional driver identity (`--driver` / `TICK_HUB_DRIVER`).
    pub driver: Option<String>,
    /// Optional ops-state label.
    pub label: Option<String>,
    /// Number of `ACTION:` instructions emitted during the tick.
    pub actions_emitted: usize,
    /// Reminder names whose fired-state timestamp advanced during the tick.
    pub fired_reminders: Vec<String>,
    /// Process ID that executed the tick.
    pub pid: u32,
}

impl TickRunRecord {
    /// Serialize to a canonical JSON object.
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("epoch".into(), Value::Number(self.epoch.into()));
        obj.insert("mode".into(), Value::String(self.mode.clone()));
        if let Some(driver) = &self.driver {
            obj.insert("driver".into(), Value::String(driver.clone()));
        }
        if let Some(label) = &self.label {
            obj.insert("label".into(), Value::String(label.clone()));
        }
        obj.insert(
            "actions_emitted".into(),
            Value::Number((self.actions_emitted as u64).into()),
        );
        obj.insert(
            "fired_reminders".into(),
            Value::Array(
                self.fired_reminders
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        obj.insert("pid".into(), Value::Number(self.pid.into()));
        Value::Object(obj)
    }

    /// Parse one JSON object produced by [`Self::to_json_value`].
    pub fn from_json_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let epoch = obj.get("epoch")?.as_i64()?;
        let mode = obj.get("mode")?.as_str()?.to_string();
        let driver = obj
            .get("driver")
            .and_then(Value::as_str)
            .map(str::to_string);
        let label = obj.get("label").and_then(Value::as_str).map(str::to_string);
        let actions_emitted = usize::try_from(obj.get("actions_emitted")?.as_u64()?).ok()?;
        let fired_reminders = obj
            .get("fired_reminders")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let pid = u32::try_from(obj.get("pid").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0);
        Some(Self {
            epoch,
            mode,
            driver,
            label,
            actions_emitted,
            fired_reminders,
            pid,
        })
    }
}

/// Return sorted reminder names whose fired-state epoch changed during a tick
/// (excluding internal reserved keys).
pub fn advanced_reminders(
    before: &BTreeMap<String, i64>,
    after: &BTreeMap<String, i64>,
) -> Vec<String> {
    after
        .iter()
        .filter(|(key, value)| {
            !key.starts_with(INTERNAL_STATE_PREFIX) && before.get(*key) != Some(*value)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Append one run record as a single JSON line.
pub fn append_run_log(path: &Path, record: &TickRunRecord) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let line = serde_json::to_string(&record.to_json_value())
        .expect("TickRunRecord is always JSON-serializable");
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")?;
    file.flush()
}

/// Load all valid run records from a JSONL run log. Missing files return empty;
/// malformed lines are skipped rather than hiding readable history.
pub fn read_run_log(path: &Path) -> Vec<TickRunRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let value: Value = serde_json::from_str(trimmed).ok()?;
            TickRunRecord::from_json_value(&value)
        })
        .collect()
}

fn age_text(now: i64, then: i64) -> String {
    let secs = now.saturating_sub(then).max(0);
    if secs < 90 {
        return format!("{secs}s ago");
    }
    let mins = secs / 60;
    if mins < 90 {
        return format!("{mins}min ago");
    }
    let hours = mins / 60;
    if hours < 48 {
        return format!("{hours}h ago");
    }
    format!("{}d ago", hours / 24)
}

/// Filter records within `[now - hours*3600, ..]`, ordered newest-first.
pub fn recent_runs(records: &[TickRunRecord], now: i64, hours: i64) -> Vec<TickRunRecord> {
    let cutoff = now.saturating_sub(hours.saturating_mul(3600));
    let mut indexed: Vec<(usize, &TickRunRecord)> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.epoch >= cutoff)
        .collect();
    indexed.sort_by(|(idx_a, a), (idx_b, b)| b.epoch.cmp(&a.epoch).then_with(|| idx_b.cmp(idx_a)));
    indexed
        .into_iter()
        .map(|(_, record)| record.clone())
        .collect()
}

/// Render human-readable tick history for the last `hours` hours.
pub fn render_history(
    records: &[TickRunRecord],
    log_path: &Path,
    now: i64,
    hours: i64,
    limit: usize,
) -> String {
    let runs = recent_runs(records, now, hours);
    let flush_count = runs.iter().filter(|r| r.mode == "flush").count();
    let dry_count = runs.iter().filter(|r| r.mode == "dry-run").count();
    let with_actions = runs.iter().filter(|r| r.actions_emitted > 0).count();
    let mut out = Vec::new();
    out.push(format!("Tick history for last {hours}h"));
    out.push(format!(
        "- runs: {} total ({flush_count} flush, {dry_count} dry-run), {with_actions} emitted ACTION(s)",
        runs.len()
    ));
    out.push(format!("- run log: {}", log_path.display()));
    out.push(String::new());
    out.push("Recent runs:".to_string());
    if runs.is_empty() {
        out.push("- none in window".to_string());
    } else {
        for run in runs.iter().take(limit) {
            let fired = if run.fired_reminders.is_empty() {
                "none".to_string()
            } else {
                run.fired_reminders.join(",")
            };
            let mut line = format!(
                "- {} epoch={}: mode={} actions={} fired={}",
                age_text(now, run.epoch),
                run.epoch,
                run.mode,
                run.actions_emitted,
                fired
            );
            if let Some(driver) = &run.driver {
                line.push_str(&format!(" driver={driver}"));
            }
            if let Some(label) = &run.label {
                line.push_str(&format!(" label={label}"));
            }
            line.push_str(&format!(" pid={}", run.pid));
            out.push(line);
        }
    }
    out.join("\n")
}

/// Render JSON tick history for the last `hours` hours.
pub fn render_history_json(
    records: &[TickRunRecord],
    now: i64,
    hours: i64,
    limit: usize,
) -> String {
    let runs = recent_runs(records, now, hours);
    let flush_count = runs.iter().filter(|r| r.mode == "flush").count();
    let dry_count = runs.iter().filter(|r| r.mode == "dry-run").count();
    let with_actions = runs.iter().filter(|r| r.actions_emitted > 0).count();
    let mut root = Map::new();
    root.insert("schema".into(), Value::String("tick-hub-history/v1".into()));
    root.insert("hours".into(), Value::Number(hours.into()));
    root.insert("now".into(), Value::Number(now.into()));
    root.insert("total".into(), Value::Number((runs.len() as u64).into()));
    root.insert("flush".into(), Value::Number((flush_count as u64).into()));
    root.insert("dry_run".into(), Value::Number((dry_count as u64).into()));
    root.insert(
        "with_actions".into(),
        Value::Number((with_actions as u64).into()),
    );
    root.insert(
        "runs".into(),
        Value::Array(
            runs.iter()
                .take(limit)
                .map(TickRunRecord::to_json_value)
                .collect(),
        ),
    );
    serde_json::to_string_pretty(&Value::Object(root)).expect("history JSON is always serializable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_log(label: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "tick-hub-history-{label}-{}-{nonce}.jsonl",
            std::process::id()
        ))
    }

    #[test]
    fn run_log_round_trips_and_skips_malformed_lines() {
        let path = temp_log("roundtrip");
        let r1 = TickRunRecord {
            epoch: 10_000,
            mode: "flush".into(),
            driver: Some("systemd-timer".into()),
            label: Some("host-a".into()),
            actions_emitted: 2,
            fired_reminders: vec!["disk_free".into(), "sync".into()],
            pid: 42,
        };
        let r2 = TickRunRecord {
            epoch: 10_900,
            mode: "dry-run".into(),
            driver: None,
            label: None,
            actions_emitted: 0,
            fired_reminders: Vec::new(),
            pid: 43,
        };
        append_run_log(&path, &r1).unwrap();
        let mut fh = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(fh, "not json at all").unwrap();
        drop(fh);
        append_run_log(&path, &r2).unwrap();

        let loaded = read_run_log(&path);
        assert_eq!(loaded, vec![r1, r2]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn render_history_filters_by_hours_orders_newest_first_and_limits() {
        let records = vec![
            TickRunRecord {
                epoch: 1_000,
                mode: "flush".into(),
                driver: None,
                label: None,
                actions_emitted: 1,
                fired_reminders: vec!["old".into()],
                pid: 1,
            },
            TickRunRecord {
                epoch: 90_000,
                mode: "flush".into(),
                driver: Some("systemd".into()),
                label: Some("box".into()),
                actions_emitted: 3,
                fired_reminders: vec!["a".into(), "b".into()],
                pid: 2,
            },
            TickRunRecord {
                epoch: 93_000,
                mode: "dry-run".into(),
                driver: None,
                label: None,
                actions_emitted: 0,
                fired_reminders: Vec::new(),
                pid: 3,
            },
        ];
        let text = render_history(&records, Path::new("/tmp/runs.jsonl"), 93_600, 2, 1);
        assert!(text.contains("Tick history for last 2h"));
        assert!(text.contains("2 total (1 flush, 1 dry-run), 1 emitted ACTION(s)"));
        assert!(text.contains("epoch=93000: mode=dry-run actions=0 fired=none pid=3"));
        assert!(!text.contains("epoch=90000"), "limit=1 must cap list");
        assert!(!text.contains("epoch=1000"), "older than 2h excluded");

        let json: Value =
            serde_json::from_str(&render_history_json(&records, 93_600, 2, 10)).unwrap();
        assert_eq!(json["total"], 2);
        assert_eq!(json["runs"][0]["epoch"], 93_000);
        assert_eq!(json["runs"][1]["epoch"], 90_000);
    }
}
