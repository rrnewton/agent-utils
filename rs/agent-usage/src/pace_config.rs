//! Typed configuration and lane-count input for `agent-usage pace`.
//!
//! Configuration files may be TOML (default) or JSON (selected automatically when the path ends
//! in `.json` or the content begins with `{`).

use crate::jog::{DEFAULT_MARGIN_HOURS, WEEK_HOURS};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Default burn window for pacing calculations: 3 hours.
pub const DEFAULT_BURN_WINDOW_SECS: i64 = 10_800;

/// Default minimum covered history required before printing a burn ratio: 30 minutes.
pub const DEFAULT_MIN_BURN_COVERED_SECS: i64 = 1_800;

/// Default maximum sample age before a bucket is marked `STALE`: 3 hours.
pub const DEFAULT_STALE_LIMIT_SECS: i64 = 10_800;

/// Default lower ratio bound for bucket state `ON`.
pub const DEFAULT_ON_RATIO_MIN: f64 = 0.8;

/// Default upper ratio bound for bucket state `ON`.
pub const DEFAULT_ON_RATIO_MAX: f64 = 1.25;

/// Default minimum deficit (in lanes) that triggers `ACTION: quota_pick`.
pub const DEFAULT_PICK_ACTION_MIN_DEFICIT: f64 = 1.0;

fn default_margin_hours() -> f64 {
    DEFAULT_MARGIN_HOURS
}
fn default_burn_window_secs() -> i64 {
    DEFAULT_BURN_WINDOW_SECS
}
fn default_min_burn_covered_secs() -> i64 {
    DEFAULT_MIN_BURN_COVERED_SECS
}
fn default_stale_limit_secs() -> i64 {
    DEFAULT_STALE_LIMIT_SECS
}
fn default_on_ratio_min() -> f64 {
    DEFAULT_ON_RATIO_MIN
}
fn default_on_ratio_max() -> f64 {
    DEFAULT_ON_RATIO_MAX
}
fn default_pick_action_min_deficit() -> f64 {
    DEFAULT_PICK_ACTION_MIN_DEFICIT
}
fn default_work_class() -> String {
    "lane".to_string()
}
fn default_bucket_work_classes() -> Vec<String> {
    vec!["lane".to_string()]
}

/// Top-level pacing configuration (`--config FILE`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaceConfig {
    /// Target finish margin before each bucket's weekly reset, in hours (default `24.0`).
    #[serde(default = "default_margin_hours")]
    pub margin_hours: f64,
    /// Trailing burn window in seconds (default `10800` = 3 h).
    #[serde(default = "default_burn_window_secs")]
    pub burn_window_secs: i64,
    /// Minimum covered seconds inside the burn window required before reporting a ratio
    /// (default `1800` = 30 m). Prevents short noisy segments from producing bogus ratios.
    #[serde(default = "default_min_burn_covered_secs")]
    pub min_burn_covered_secs: i64,
    /// Maximum age of the newest reading before a bucket becomes `STALE` (default `10800` = 3 h).
    #[serde(default = "default_stale_limit_secs")]
    pub stale_limit_secs: i64,
    /// Lower bound of `actual / jog` ratio considered `ON` pace (default `0.8`).
    #[serde(default = "default_on_ratio_min")]
    pub on_ratio_min: f64,
    /// Upper bound of `actual / jog` ratio considered `ON` pace (default `1.25`).
    #[serde(default = "default_on_ratio_max")]
    pub on_ratio_max: f64,
    /// Minimum lane deficit that emits an `ACTION: quota_pick` line (default `1.0`).
    #[serde(default = "default_pick_action_min_deficit")]
    pub pick_action_min_deficit: f64,
    /// Primary work class reported on the `PACE: pick` line (default `"lane"`).
    #[serde(default = "default_work_class")]
    pub default_work_class: String,
    /// Configured subscription buckets in display order.
    #[serde(default)]
    pub buckets: Vec<BucketConfig>,
}

/// Per-bucket pacing configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketConfig {
    /// Stable bucket name printed in reports, e.g. `agy-gemini`, `agy-3p`, `claude`, `codex`.
    pub name: String,
    /// `agent-usage` provider name: `claude`, `codex` or `agy`.
    pub provider: String,
    /// Primary `agent-usage` meter id (e.g. `weekly_all`, `codex:weekly`, `agy:weekly`, `3p:weekly`).
    pub meter_id: String,
    /// Fallback meter ids that map to the same weekly bucket (e.g. `seven_day` for Claude).
    #[serde(default)]
    pub meter_aliases: Vec<String>,
    /// Optional human account/login label (purely informational when identifying shared logins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Maximum concurrent lanes allowed on this bucket (`None` means uncapped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_cap: Option<f64>,
    /// Fallback lane rate `b_i` (percentage points burned per lane-hour) used when no measured
    /// lane-count history is available. Marked `ASSUMED` in reports.
    pub default_lane_rate: f64,
    /// Optional per-bucket override of `PaceConfig::margin_hours`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin_hours: Option<f64>,
    /// Work classes this bucket can serve (default `["lane"]`).
    #[serde(default = "default_bucket_work_classes")]
    pub work_classes: Vec<String>,
}

impl BucketConfig {
    /// Whether `meter_id` matches this bucket's primary id or any configured alias.
    pub fn matches_meter(&self, meter_id: &str) -> bool {
        self.meter_id == meter_id || self.meter_aliases.iter().any(|a| a == meter_id)
    }
}

impl PaceConfig {
    /// Built-in default configuration covering the four standard weekly buckets
    /// (`agy-gemini`, `agy-3p`, `claude`, `codex`).
    pub fn default_standard() -> Self {
        Self {
            margin_hours: DEFAULT_MARGIN_HOURS,
            burn_window_secs: DEFAULT_BURN_WINDOW_SECS,
            min_burn_covered_secs: DEFAULT_MIN_BURN_COVERED_SECS,
            stale_limit_secs: DEFAULT_STALE_LIMIT_SECS,
            on_ratio_min: DEFAULT_ON_RATIO_MIN,
            on_ratio_max: DEFAULT_ON_RATIO_MAX,
            pick_action_min_deficit: DEFAULT_PICK_ACTION_MIN_DEFICIT,
            default_work_class: default_work_class(),
            buckets: vec![
                BucketConfig {
                    name: "agy-gemini".into(),
                    provider: "agy".into(),
                    meter_id: "agy:weekly".into(),
                    meter_aliases: vec![],
                    account: None,
                    lane_cap: Some(4.0),
                    default_lane_rate: 0.20,
                    margin_hours: None,
                    work_classes: vec!["lane".into()],
                },
                BucketConfig {
                    name: "agy-3p".into(),
                    provider: "agy".into(),
                    meter_id: "3p:weekly".into(),
                    meter_aliases: vec![],
                    account: None,
                    lane_cap: Some(4.0),
                    default_lane_rate: 0.50,
                    margin_hours: None,
                    work_classes: vec!["lane".into()],
                },
                BucketConfig {
                    name: "claude".into(),
                    provider: "claude".into(),
                    meter_id: "weekly_all".into(),
                    meter_aliases: vec!["seven_day".into()],
                    account: None,
                    lane_cap: Some(4.0),
                    default_lane_rate: 0.33,
                    margin_hours: None,
                    work_classes: vec!["lane".into(), "coord".into(), "review".into()],
                },
                BucketConfig {
                    name: "codex".into(),
                    provider: "codex".into(),
                    meter_id: "codex:weekly".into(),
                    meter_aliases: vec!["seven_day".into()],
                    account: None,
                    lane_cap: Some(6.0),
                    default_lane_rate: 0.47,
                    margin_hours: None,
                    work_classes: vec!["lane".into(), "review".into()],
                },
            ],
        }
    }

    /// Parse a pacing configuration from TOML or JSON text and validate its fields.
    pub fn parse(text: &str, path_hint: Option<&Path>) -> Result<Self, String> {
        let is_json = path_hint
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            || text.trim_start().starts_with('{');
        let cfg: PaceConfig = if is_json {
            serde_json::from_str(text).map_err(|e| format!("invalid JSON pace config: {e}"))?
        } else {
            toml::from_str(text).map_err(|e| format!("invalid TOML pace config: {e}"))?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Load and validate a pacing configuration from `path`.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read pace config {}: {e}", path.display()))?;
        Self::parse(&text, Some(path))
    }

    /// Validate invariants on rates, caps, windows and bucket definitions.
    pub fn validate(&self) -> Result<(), String> {
        if !(0.0..WEEK_HOURS).contains(&self.margin_hours) {
            return Err(format!(
                "margin_hours must be in [0, {WEEK_HOURS}), got {}",
                self.margin_hours
            ));
        }
        if self.min_burn_covered_secs < 60 {
            return Err(format!(
                "min_burn_covered_secs must be at least 60, got {}",
                self.min_burn_covered_secs
            ));
        }
        if self.burn_window_secs < self.min_burn_covered_secs {
            return Err(format!(
                "burn_window_secs ({}) must be >= min_burn_covered_secs ({})",
                self.burn_window_secs, self.min_burn_covered_secs
            ));
        }
        if self.stale_limit_secs <= 0 {
            return Err(format!(
                "stale_limit_secs must be positive, got {}",
                self.stale_limit_secs
            ));
        }
        if self.on_ratio_min <= 0.0 || self.on_ratio_max < self.on_ratio_min {
            return Err(format!(
                "invalid on_ratio bounds [{}, {}]",
                self.on_ratio_min, self.on_ratio_max
            ));
        }
        if self.buckets.is_empty() {
            return Err("pace config must define at least one bucket".into());
        }
        for b in &self.buckets {
            if b.name.trim().is_empty() {
                return Err("bucket name must not be empty".into());
            }
            if !b.default_lane_rate.is_finite() || b.default_lane_rate <= 0.0 {
                return Err(format!(
                    "bucket {:?}: default_lane_rate must be positive, got {}",
                    b.name, b.default_lane_rate
                ));
            }
            if let Some(c) = b.lane_cap {
                if !c.is_finite() || c <= 0.0 {
                    return Err(format!(
                        "bucket {:?}: lane_cap must be positive, got {c}",
                        b.name
                    ));
                }
            }
            if let Some(m) = b.margin_hours {
                if !(0.0..WEEK_HOURS).contains(&m) {
                    return Err(format!(
                        "bucket {:?}: margin_hours must be in [0, {WEEK_HOURS}), got {m}",
                        b.name
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Optional lane-count and measured-rate input passed via `--lanes FILE` (JSON).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LanesInput {
    /// Unix timestamp of the snapshot, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<i64>,
    /// Per-bucket lane counts and optional pre-measured lane rates.
    #[serde(default)]
    pub buckets: HashMap<String, BucketLaneInfo>,
    /// Optional trailing lane-count history used to compute measured `b_i = points / lane_hours`.
    #[serde(default)]
    pub samples: Vec<LaneSample>,
}

/// Per-bucket lane snapshot / measurement entry inside [`LanesInput`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BucketLaneInfo {
    /// Currently working lanes on this bucket.
    #[serde(default)]
    pub active_lanes: f64,
    /// Pre-measured percentage points per lane-hour (`b_i`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_lane_rate: Option<f64>,
    /// Trailing duration (hours) over which `measured_lane_rate` was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_hours: Option<f64>,
    /// Average working lanes during that measurement window (defaults to `active_lanes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_lanes: Option<f64>,
    /// Optional observed burn rate override (percentage points per hour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_burn_pct_per_hour: Option<f64>,
}

/// One timestamped observation of working lane counts per bucket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneSample {
    /// Unix seconds.
    pub ts: i64,
    /// Working lanes per bucket name at `ts`.
    pub lanes: HashMap<String, f64>,
}

impl LanesInput {
    /// Parse a `--lanes` JSON file.
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("invalid lanes JSON: {e}"))
    }

    /// Load a `--lanes` JSON file from `path`.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read lanes file {}: {e}", path.display()))?;
        Self::parse(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toml_and_json_configs() {
        let toml_text = r#"
margin_hours = 24.0
burn_window_secs = 10800
min_burn_covered_secs = 1800

[[buckets]]
name = "claude"
provider = "claude"
meter_id = "weekly_all"
meter_aliases = ["seven_day"]
lane_cap = 4.0
default_lane_rate = 0.33
work_classes = ["lane", "coord"]
"#;
        let cfg = PaceConfig::parse(toml_text, None).unwrap();
        assert_eq!(cfg.margin_hours, 24.0);
        assert_eq!(cfg.buckets.len(), 1);
        assert!(cfg.buckets[0].matches_meter("weekly_all"));
        assert!(cfg.buckets[0].matches_meter("seven_day"));
        assert!(!cfg.buckets[0].matches_meter("session"));

        let json_text = serde_json::to_string(&cfg).unwrap();
        let cfg2 = PaceConfig::parse(&json_text, None).unwrap();
        assert_eq!(cfg, cfg2);
    }

    #[test]
    fn rejects_invalid_config() {
        let empty = "margin_hours = 24.0\nbuckets = []\n";
        assert!(PaceConfig::parse(empty, None).is_err());

        let bad_rate = r#"
[[buckets]]
name = "claude"
provider = "claude"
meter_id = "weekly_all"
default_lane_rate = 0.0
"#;
        assert!(PaceConfig::parse(bad_rate, None).is_err());
    }
}
