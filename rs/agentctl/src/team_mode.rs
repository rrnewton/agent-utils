//! Team mode (#2923 agentctl-team-mode-hierarchy-health): the opinionated
//! org-tree layer over the control tree — daily report rows, an hourly
//! hierarchy-health duty, a live-direct-report cap, and orphan pings.
//!
//! Everything here is advisory and fail-open. A malformed or absent
//! `REGISTRY/team-mode.json` disables the duties and names the reason; it
//! never refuses a command. Report days and shown times are US Eastern,
//! using the same no-timezone-database rules as `format_et`.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDate, TimeZone, Timelike};
use serde_json::Value;

/// The team-mode configuration file in a registry.
pub const TEAM_MODE_FILE: &str = "team-mode.json";
/// The configuration schema this build reads.
pub const TEAM_MODE_SCHEMA: &str = "agentctl-team-mode/v1";
/// The daily report row schema.
pub const REPORT_SCHEMA: &str = "agentctl-report/v1";
/// Role names a record's `team_roles` may carry.
pub const TEAM_ROLES: [&str; 3] = ["liaison", "coordinator", "worker"];
/// Report states a daily row may carry.
pub const REPORT_STATES: [&str; 4] = ["productive", "blocked", "idle", "dead"];

const KNOWN_KEYS: [&str; 8] = [
    "schema",
    "enabled",
    "direct_report_cap",
    "idle_hours",
    "report_due_et",
    "missing_row_grace_hours",
    "misc_lieutenant",
    "retention_days",
];

/// A manager in another registry, acknowledged so its reports are not
/// pinged as orphans forever.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalManager {
    /// The external manager agent's name.
    pub agent: String,
    /// The absolute registry path that manager is registered in.
    pub registry: String,
}

/// Team-mode configuration, with the design's defaults applied.
#[derive(Clone, Debug)]
pub struct TeamModeConfig {
    /// Whether team mode's duties and warnings are on for this registry.
    pub enabled: bool,
    /// Most live direct reports one manager may hold before warnings fire.
    pub direct_report_cap: usize,
    /// Hours without activity evidence before a report counts idle.
    pub idle_hours: f64,
    /// `(hour, minute)` Eastern wall time the daily row is due.
    pub report_due_et: (u32, u32),
    /// Hours past the due time before a missing row is reported.
    pub missing_row_grace_hours: f64,
    /// The lieutenant one-off workers are moved under.
    pub misc_lieutenant: String,
    /// Days of report archive kept before days list as prunable.
    pub retention_days: i64,
    /// Managers in other registries acknowledged for orphan purposes.
    pub external_managers: Vec<ExternalManager>,
}

impl Default for TeamModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            direct_report_cap: 5,
            idle_hours: 12.0,
            report_due_et: (21, 0),
            missing_row_grace_hours: 2.0,
            misc_lieutenant: "misc".to_owned(),
            retention_days: 400,
            external_managers: Vec::new(),
        }
    }
}

/// The outcome of loading [`TEAM_MODE_FILE`]: a configuration (disabled when
/// the file is absent) and, when the file could not be used, the reason.
/// Loading never fails the caller.
#[derive(Clone, Debug)]
pub struct TeamModeLoad {
    /// The configuration in force (defaults when the file is unusable).
    pub config: TeamModeConfig,
    /// Why the file could not be used, when it could not.
    pub error: Option<String>,
}

impl TeamModeLoad {
    /// Team mode is on only with a readable file that enables it.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.error.is_none() && self.config.enabled
    }
}

fn parse_due(value: &str) -> Result<(u32, u32), String> {
    let (hour, minute) = value
        .split_once(':')
        .ok_or_else(|| format!("report_due_et {value:?} is not HH:MM"))?;
    let hour: u32 = hour
        .parse()
        .map_err(|_| format!("report_due_et {value:?} has no numeric hour"))?;
    let minute: u32 = minute
        .parse()
        .map_err(|_| format!("report_due_et {value:?} has no numeric minute"))?;
    if hour > 23 || minute > 59 {
        return Err(format!("report_due_et {value:?} is outside 00:00-23:59"));
    }
    Ok((hour, minute))
}

fn parse_config(document: &Value) -> Result<TeamModeConfig, String> {
    let object = document
        .as_object()
        .ok_or_else(|| "team-mode.json is not a JSON object".to_owned())?;
    for key in object.keys() {
        if !KNOWN_KEYS.contains(&key.as_str()) && key != "external_managers" {
            return Err(format!("unknown key {key:?}"));
        }
    }
    if let Some(schema) = object.get("schema") {
        if schema.as_str() != Some(TEAM_MODE_SCHEMA) {
            return Err(format!("schema {schema} is not {TEAM_MODE_SCHEMA}"));
        }
    }
    let mut config = TeamModeConfig::default();
    if let Some(value) = object.get("enabled") {
        config.enabled = value
            .as_bool()
            .ok_or_else(|| "enabled is not a boolean".to_owned())?;
    }
    if let Some(value) = object.get("direct_report_cap") {
        let cap = value
            .as_u64()
            .ok_or_else(|| "direct_report_cap is not a non-negative integer".to_owned())?;
        config.direct_report_cap =
            usize::try_from(cap).map_err(|_| "direct_report_cap is too large".to_owned())?;
    }
    if let Some(value) = object.get("idle_hours") {
        config.idle_hours = value
            .as_f64()
            .filter(|hours| *hours > 0.0)
            .ok_or_else(|| "idle_hours is not a positive number".to_owned())?;
    }
    if let Some(value) = object.get("report_due_et") {
        let text = value
            .as_str()
            .ok_or_else(|| "report_due_et is not a string".to_owned())?;
        config.report_due_et = parse_due(text)?;
    }
    if let Some(value) = object.get("missing_row_grace_hours") {
        config.missing_row_grace_hours = value
            .as_f64()
            .filter(|hours| *hours >= 0.0)
            .ok_or_else(|| "missing_row_grace_hours is not a non-negative number".to_owned())?;
    }
    if let Some(value) = object.get("misc_lieutenant") {
        let name = value
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| "misc_lieutenant is not a non-empty string".to_owned())?;
        config.misc_lieutenant = name.to_owned();
    }
    if let Some(value) = object.get("retention_days") {
        config.retention_days = value
            .as_i64()
            .filter(|days| *days > 0)
            .ok_or_else(|| "retention_days is not a positive integer".to_owned())?;
    }
    if let Some(value) = object.get("external_managers") {
        let entries = value
            .as_array()
            .ok_or_else(|| "external_managers is not an array".to_owned())?;
        for entry in entries {
            let agent = entry
                .get("agent")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| "an external_managers entry has no agent".to_owned())?;
            let registry = entry
                .get("registry")
                .and_then(Value::as_str)
                .filter(|path| !path.trim().is_empty())
                .ok_or_else(|| "an external_managers entry has no registry".to_owned())?;
            config.external_managers.push(ExternalManager {
                agent: agent.to_owned(),
                registry: registry.to_owned(),
            });
        }
    }
    Ok(config)
}

/// Load `REGISTRY/team-mode.json`. Absent means disabled with no error; a
/// file that cannot be read or parsed means disabled with the reason named.
#[must_use]
pub fn load(registry: &Path) -> TeamModeLoad {
    let path = registry.join(TEAM_MODE_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return TeamModeLoad {
                config: TeamModeConfig::default(),
                error: None,
            };
        }
        Err(error) => {
            return TeamModeLoad {
                config: TeamModeConfig::default(),
                error: Some(format!("cannot read {}: {error}", path.display())),
            };
        }
    };
    let parsed = serde_json::from_str::<Value>(&text)
        .map_err(|error| format!("{} does not parse: {error}", path.display()))
        .and_then(|document| parse_config(&document));
    match parsed {
        Ok(config) => TeamModeLoad {
            config,
            error: None,
        },
        Err(reason) => TeamModeLoad {
            config: TeamModeConfig::default(),
            error: Some(reason),
        },
    }
}

/// Whether `edge` names an acknowledged external manager.
#[must_use]
pub fn external_manager_acknowledged(config: &TeamModeConfig, agent: &str, registry: &str) -> bool {
    config
        .external_managers
        .iter()
        .any(|entry| entry.agent == agent && entry.registry == registry)
}

/// Parse a `--team-role` value: a comma-separated list drawn from
/// [`TEAM_ROLES`], deduplicated in the order given.
///
/// # Errors
/// An empty value, an empty item, or a name outside [`TEAM_ROLES`].
pub fn parse_team_roles(value: &str) -> Result<Vec<String>, String> {
    let mut roles: Vec<String> = Vec::new();
    for item in value.split(',') {
        let role = item.trim();
        if role.is_empty() {
            return Err(format!(
                "team roles {value:?} holds an empty item; name roles from {}",
                TEAM_ROLES.join(", ")
            ));
        }
        if !TEAM_ROLES.contains(&role) {
            return Err(format!(
                "unknown team role {role:?}; name roles from {}",
                TEAM_ROLES.join(", ")
            ));
        }
        if !roles.iter().any(|kept| kept == role) {
            roles.push(role.to_owned());
        }
    }
    if roles.is_empty() {
        return Err(format!(
            "no team roles named; name roles from {}",
            TEAM_ROLES.join(", ")
        ));
    }
    Ok(roles)
}

// --- Eastern time ------------------------------------------------------------
// America/New_York without a timezone database, the same rules `format_et`
// uses: EDT (UTC-4) from the second Sunday of March at 07:00 UTC, EST
// (UTC-5) from the first Sunday of November at 06:00 UTC.

fn nth_sunday_utc(year: i32, month: u32, nth: u32) -> chrono::DateTime<chrono::Utc> {
    let first = chrono::Utc
        .with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .unwrap_or_default();
    let offset = (7 - chrono::Datelike::weekday(&first).num_days_from_sunday()) % 7;
    first + chrono::Duration::days(i64::from(offset + 7 * (nth - 1)))
}

/// The Eastern offset from UTC, in hours, at unix time `unix`.
#[must_use]
pub fn et_offset_hours(unix: f64) -> i64 {
    let utc = chrono::Utc
        .timestamp_opt(unix as i64, 0)
        .single()
        .unwrap_or_default();
    let year = utc.year();
    let edt_start = nth_sunday_utc(year, 3, 2) + chrono::Duration::hours(7);
    let edt_end = nth_sunday_utc(year, 11, 1) + chrono::Duration::hours(6);
    if utc >= edt_start && utc < edt_end {
        -4
    } else {
        -5
    }
}

fn et_datetime(unix: f64) -> chrono::DateTime<chrono::FixedOffset> {
    let utc = chrono::Utc
        .timestamp_opt(unix as i64, 0)
        .single()
        .unwrap_or_default();
    let zone = chrono::FixedOffset::east_opt((et_offset_hours(unix) * 3_600) as i32)
        .unwrap_or_else(|| chrono::FixedOffset::east_opt(0).expect("zero offset is valid"));
    utc.with_timezone(&zone)
}

/// The Eastern calendar date (`YYYY-MM-DD`) at unix time `unix`: the report
/// day a row written then belongs to.
#[must_use]
pub fn et_date(unix: f64) -> String {
    et_datetime(unix).format("%Y-%m-%d").to_string()
}

/// `2026-12-07 21:05 ET` for a unix time, for shown times in notices.
#[must_use]
pub fn format_et(unix: f64) -> String {
    et_datetime(unix).format("%Y-%m-%d %H:%M ET").to_string()
}

/// `2026-12-08T02:05:00Z` for a unix time: stored timestamps stay UTC.
#[must_use]
pub fn format_unix_utc(unix: f64) -> String {
    chrono::Utc
        .timestamp_opt(unix as i64, 0)
        .single()
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// The unix time at which report day `date`'s row comes due (its
/// `report_due_et` wall time that Eastern day). `None` for a bad date.
#[must_use]
pub fn et_due_unix(date: &str, due: (u32, u32)) -> Option<f64> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    // 21:00-style due times are never inside the 02:00 transition hour, so
    // the offset at midday UTC of that date is the day's offset.
    let midday = chrono::Utc
        .with_ymd_and_hms(day.year(), day.month(), day.day(), 12, 0, 0)
        .single()?;
    let offset = et_offset_hours(midday.timestamp() as f64);
    let wall = day.and_hms_opt(due.0, due.1, 0)?;
    let utc = wall - chrono::Duration::hours(offset);
    Some(utc.and_utc().timestamp() as f64)
}

/// `date` shifted by `days` (negative for earlier days).
#[must_use]
pub fn date_add_days(date: &str, days: i64) -> Option<String> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let shifted = day.checked_add_signed(chrono::Duration::days(days))?;
    Some(shifted.format("%Y-%m-%d").to_string())
}

/// Whole days from `earlier` to `later` (both `YYYY-MM-DD`).
#[must_use]
pub fn date_diff_days(earlier: &str, later: &str) -> Option<i64> {
    let earlier = NaiveDate::parse_from_str(earlier, "%Y-%m-%d").ok()?;
    let later = NaiveDate::parse_from_str(later, "%Y-%m-%d").ok()?;
    Some((later - earlier).num_days())
}

/// The hour-of-day in Eastern time at `unix` (for hourly-bound tests).
#[must_use]
pub fn et_hour(unix: f64) -> u32 {
    et_datetime(unix).hour()
}

/// `REGISTRY/reports/<date>/<report>.json`.
#[must_use]
pub fn report_path(registry: &Path, date: &str, report: &str) -> PathBuf {
    agent_queue::registry::reports_directory(registry)
        .join(date)
        .join(format!("{report}.json"))
}

// --- daily report rows ---------------------------------------------------------

/// Whether `date` is a well-formed report day (`YYYY-MM-DD`).
#[must_use]
pub fn valid_report_date(date: &str) -> bool {
    NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

/// Validate a row's state and blocker pairing.
///
/// # Errors
/// An unknown state, `blocked` without a blocker, or a blocker named for a
/// state other than `blocked`.
pub fn validate_report_state(state: &str, blocked_on: Option<&str>) -> Result<(), String> {
    if !REPORT_STATES.contains(&state) {
        return Err(format!(
            "unknown report state {state:?}; name one of {}",
            REPORT_STATES.join(", ")
        ));
    }
    match (state, blocked_on) {
        ("blocked", Some(blocker)) if !blocker.trim().is_empty() => Ok(()),
        ("blocked", _) => {
            Err("a blocked row must name whom it is blocked on (--blocked-on NAME)".to_owned())
        }
        (_, Some(_)) => Err(format!(
            "state {state:?} takes no --blocked-on; only a blocked row names its blocker"
        )),
        (_, None) => Ok(()),
    }
}

/// Write one row atomically, replacing the same report's row for that date.
/// Returns the path written and whether a row was replaced.
///
/// # Errors
/// The date directory cannot be created privately, or the write fails.
pub fn write_row(registry: &Path, row: &Value) -> Result<(PathBuf, bool), String> {
    let date = row
        .get("date")
        .and_then(Value::as_str)
        .filter(|date| valid_report_date(date))
        .ok_or_else(|| "report row has no valid date".to_owned())?;
    let report = row
        .get("report")
        .and_then(Value::as_str)
        .filter(|name| agent_queue::registry::is_agent_name(name))
        .ok_or_else(|| "report row has no valid report name".to_owned())?;
    let directory = agent_queue::registry::reports_directory(registry).join(date);
    agent_queue::fsio::create_private_directory(&directory, "team-mode report archive", true, true)
        .map_err(|error| error.to_string())?;
    let path = directory.join(format!("{report}.json"));
    let replaced = path.is_file();
    agent_queue::fsio::atomic_json(&path, row).map_err(|error| error.to_string())?;
    Ok((path, replaced))
}

/// One date's rows from the archive, sorted by report name, plus one error
/// line per unreadable or malformed row file. A missing date directory is
/// an empty day, not an error.
#[must_use]
pub fn read_rows(registry: &Path, date: &str) -> (Vec<Value>, Vec<String>) {
    let directory = agent_queue::registry::reports_directory(registry).join(date);
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (rows, errors),
        Err(error) => {
            errors.push(format!("cannot read {}: {error}", directory.display()));
            return (rows, errors);
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    for path in paths {
        match fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                serde_json::from_str::<Value>(&text).map_err(|error| error.to_string())
            }) {
            Ok(row)
                if row.get("schema").and_then(Value::as_str) == Some(REPORT_SCHEMA)
                    && row.get("report").and_then(Value::as_str).is_some() =>
            {
                rows.push(row);
            }
            Ok(_) => errors.push(format!(
                "{} is not a {REPORT_SCHEMA} row; skipped",
                path.display()
            )),
            Err(error) => errors.push(format!("cannot read {}: {error}", path.display())),
        }
    }
    rows.sort_by(|a, b| {
        a.get("report")
            .and_then(Value::as_str)
            .cmp(&b.get("report").and_then(Value::as_str))
    });
    (rows, errors)
}

/// Every report day present in the archive, oldest first.
#[must_use]
pub fn row_dates(registry: &Path) -> Vec<String> {
    let directory = agent_queue::registry::reports_directory(registry);
    let mut dates: Vec<String> = fs::read_dir(&directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_dir())
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| valid_report_date(name))
                .collect()
        })
        .unwrap_or_default();
    dates.sort();
    dates
}

/// Report days older than the retention window, oldest first: the days
/// `health.json` lists as prunable.
#[must_use]
pub fn prunable_dates(registry: &Path, today: &str, retention_days: i64) -> Vec<String> {
    row_dates(registry)
        .into_iter()
        .filter(|date| date_diff_days(date, today).is_some_and(|age| age > retention_days))
        .collect()
}

/// Remove one report day's directory. Only `report prune --apply` calls
/// this; the health duty never deletes.
///
/// # Errors
/// `date` is malformed, or the directory cannot be removed.
pub fn remove_date(registry: &Path, date: &str) -> Result<(), String> {
    if !valid_report_date(date) {
        return Err(format!("{date:?} is not a report day (YYYY-MM-DD)"));
    }
    let directory = agent_queue::registry::reports_directory(registry).join(date);
    fs::remove_dir_all(&directory)
        .map_err(|error| format!("cannot remove {}: {error}", directory.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("agentctl-team-mode-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn config_defaults_and_errors_fail_open() {
        let registry = scratch("config");
        let absent = load(&registry);
        assert!(!absent.enabled());
        assert!(absent.error.is_none());
        assert_eq!(absent.config.direct_report_cap, 5);

        fs::write(
            registry.join(TEAM_MODE_FILE),
            r#"{"schema":"agentctl-team-mode/v1","enabled":true,"direct_report_cap":3,
                "external_managers":[{"agent":"lead","registry":"/elsewhere/.agentctl"}]}"#,
        )
        .unwrap();
        let loaded = load(&registry);
        assert!(loaded.enabled());
        assert_eq!(loaded.config.direct_report_cap, 3);
        assert!(external_manager_acknowledged(
            &loaded.config,
            "lead",
            "/elsewhere/.agentctl"
        ));
        assert!(!external_manager_acknowledged(
            &loaded.config,
            "lead",
            "/here/.agentctl"
        ));

        fs::write(
            registry.join(TEAM_MODE_FILE),
            r#"{"enabled":true,"bogus":1}"#,
        )
        .unwrap();
        let broken = load(&registry);
        assert!(!broken.enabled(), "an unknown key disables, never enables");
        assert!(broken.error.unwrap().contains("bogus"));

        fs::write(registry.join(TEAM_MODE_FILE), "not json").unwrap();
        let broken = load(&registry);
        assert!(!broken.enabled());
        assert!(broken.error.is_some());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn eastern_days_follow_dst() {
        // 2026-12-08T04:30:00Z is 2026-12-07 23:30 EST.
        let winter = chrono::Utc
            .with_ymd_and_hms(2026, 12, 8, 4, 30, 0)
            .single()
            .unwrap()
            .timestamp() as f64;
        assert_eq!(et_date(winter), "2026-12-07");
        assert_eq!(format_et(winter), "2026-12-07 23:30 ET");
        // 2026-07-01T03:30:00Z is 2026-06-30 23:30 EDT.
        let summer = chrono::Utc
            .with_ymd_and_hms(2026, 7, 1, 3, 30, 0)
            .single()
            .unwrap()
            .timestamp() as f64;
        assert_eq!(et_date(summer), "2026-06-30");
        // Due 21:00 ET on 2026-12-07 is 2026-12-08T02:00:00Z (EST).
        let due = et_due_unix("2026-12-07", (21, 0)).unwrap();
        assert_eq!(format_et(due), "2026-12-07 21:00 ET");
        assert_eq!(date_add_days("2026-12-07", -7).unwrap(), "2026-11-30");
        assert_eq!(date_diff_days("2026-11-30", "2026-12-07"), Some(7));
    }

    #[test]
    fn rows_write_replace_list_and_prune() {
        let registry = scratch("rows");
        let row = serde_json::json!({
            "schema": REPORT_SCHEMA,
            "date": "2026-12-07",
            "report": "lane-a",
            "manager": "coord",
            "state": "productive",
            "deliverables": ["landed abc1234"],
            "next_step": "gate the follow-up",
        });
        let (path, replaced) = write_row(&registry, &row).unwrap();
        assert!(!replaced);
        assert!(path.ends_with("reports/2026-12-07/lane-a.json"));
        let (_, replaced) = write_row(&registry, &row).unwrap();
        assert!(replaced, "the same day replaces the row");
        let (rows, errors) = read_rows(&registry, "2026-12-07");
        assert_eq!(rows.len(), 1);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(row_dates(&registry), ["2026-12-07"]);
        assert!(prunable_dates(&registry, "2028-02-01", 400).contains(&"2026-12-07".to_owned()));
        assert!(prunable_dates(&registry, "2026-12-08", 400).is_empty());
        remove_date(&registry, "2026-12-07").unwrap();
        assert!(row_dates(&registry).is_empty());
        assert!(validate_report_state("blocked", None).is_err());
        assert!(validate_report_state("blocked", Some("gate")).is_ok());
        assert!(validate_report_state("idle", Some("gate")).is_err());
        fs::remove_dir_all(registry).unwrap();
    }

    #[test]
    fn team_roles_parse_and_refuse_unknown() {
        assert_eq!(
            parse_team_roles("liaison,coordinator").unwrap(),
            ["liaison", "coordinator"]
        );
        assert_eq!(parse_team_roles("worker, worker").unwrap(), ["worker"]);
        assert!(parse_team_roles("boss").is_err());
        assert!(parse_team_roles("").is_err());
        assert!(parse_team_roles("liaison,,worker").is_err());
    }
}
