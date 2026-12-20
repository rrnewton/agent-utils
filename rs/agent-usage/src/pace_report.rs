//! Multi-bucket pacing report builder and renderer (`--lines` and `--json`).
//!
//! Reads one or more `agent-usage` history streams, merges hosts that sample the same login into
//! one bucket (newest reading wins; a stale host never hides a fresh one), computes burn rates
//! with the configured minimum coverage guard, runs [`crate::jog`] and renders the eight-line
//! `PACE:` block (plus any triggered `ACTION:` lines) or structured JSON.

use crate::burn::{self, Point};
use crate::jog::{
    self, Bucket, BucketSplit, DeadlineRate, FinishFloor, GapAnalysis, JogProfile, PickResult,
};
use crate::model::{Sample, Status};
use crate::pace_config::{BucketConfig, LanesInput, PaceConfig};
use crate::timefmt::{human_duration, human_local_date, rfc3339_utc};
use serde::Serialize;
use std::collections::HashMap;

/// Operational state of one bucket in a pacing report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum BucketState {
    /// Bucket has reached 100% used (nothing left in this cycle).
    Done,
    /// Actual burn is within `[on_ratio_min, on_ratio_max]` of its jog share (or burn history is
    /// not yet long enough to classify).
    On,
    /// Actual burn exceeds `on_ratio_max` times its jog share.
    Over,
    /// Actual burn is below `on_ratio_min` times its jog share.
    Under,
    /// Cannot finish by the day-6 mark under its lane cap, or already past day 6 with quota left.
    Late,
    /// No fresh reading within `stale_limit_secs`. Excluded from fleet totals.
    Stale,
}

impl BucketState {
    /// Uppercase tag printed on the `PACE: bucket` line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "DONE",
            Self::On => "ON",
            Self::Over => "OVER",
            Self::Under => "UNDER",
            Self::Late => "LATE",
            Self::Stale => "STALE",
        }
    }
}

/// Basis explaining where a bucket's lane rate `b_i` came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LaneRateBasis {
    /// Bucket name.
    pub bucket: String,
    /// Percentage points burned per lane-hour (`b_i`).
    pub lane_rate: f64,
    /// `true` when using the configured fallback rather than measured lane history.
    pub assumed: bool,
    /// Measurement window length in hours when `assumed == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_hours: Option<f64>,
    /// Average working lanes during measurement when `assumed == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_lanes: Option<f64>,
}

/// Per-bucket report row inside [`PaceReport`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BucketReport {
    /// Stable bucket name.
    pub name: String,
    /// Provider name (`claude`, `codex`, `agy`).
    pub provider: String,
    /// Matched meter id.
    pub meter_id: String,
    /// Optional account label from config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Operational state.
    pub state: BucketState,
    /// Unix timestamp of the newest reading used (`None` if no sample existed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<i64>,
    /// Age of the newest reading in seconds (`None` if missing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_secs: Option<i64>,
    /// Current usage percentage (`None` if missing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_pct: Option<f64>,
    /// Remaining usage percentage (`None` if missing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_pct: Option<f64>,
    /// Unix seconds when this bucket resets (`None` if missing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// Unix seconds of the day-6 deadline (`resets_at - margin`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day6_at: Option<i64>,
    /// Hours until day-6 mark (`None` if missing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours_to_day6: Option<f64>,
    /// Configured lane cap, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lane_cap: Option<f64>,
    /// Lane rate `b_i` used for this bucket.
    pub lane_rate: f64,
    /// Whether `lane_rate` is `ASSUMED`.
    pub lane_rate_assumed: bool,
    /// Deadline calculation (`None` when `STALE`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<DeadlineRate>,
    /// Assigned jog share (`None` when `STALE`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jog_share: Option<BucketSplit>,
    /// Observed burn in percentage points per hour (`None` when insufficient coverage or `STALE`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_pct_per_hour: Option<f64>,
    /// Covered seconds behind `actual_pct_per_hour`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_covered_secs: Option<i64>,
    /// Observed burn converted to lanes (`actual_pct_per_hour / lane_rate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_lanes: Option<f64>,
    /// `actual_pct_per_hour / jog_share.pct_per_hour` (`None` when jog share is 0 or burn unknown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    /// Projected Unix seconds when the bucket hits 100% at the current burn, if before reset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_at: Option<i64>,
}

/// Triggered action line derived from the pacing numbers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaceAction {
    /// Action kind: `quota_pick`, `quota_gap` or `quota_late`.
    pub kind: String,
    /// Human-readable detail appended after `ACTION: <kind>`.
    pub detail: String,
}

/// Full structured pacing report produced by [`build`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaceReport {
    /// Reference timestamp in Unix seconds.
    pub now: i64,
    /// Reference timestamp as UTC RFC 3339.
    pub now_iso: String,
    /// `true` when at least one configured bucket is `STALE` and excluded from totals.
    pub partial: bool,
    /// Number of stale or missing buckets.
    pub stale_buckets: usize,
    /// Total observed fleet burn across fresh buckets, in lanes.
    pub actual_total_lanes: f64,
    /// Next-agent recommendation for `config.default_work_class`.
    pub pick: PickResult,
    /// Gap ceiling and dark-interval analysis.
    pub gap: GapAnalysis,
    /// Finish floor across fresh buckets.
    pub floor: FinishFloor,
    /// Ideal jog profile across the planning horizon.
    pub jog: JogProfile,
    /// Ideal total fleet burn right now (`g*(now)`), in lanes.
    pub jog_target_now: f64,
    /// `actual_total_lanes / jog_target_now` (`0.0` if target is 0).
    pub jog_ratio: f64,
    /// Per-bucket rows in config order.
    pub buckets: Vec<BucketReport>,
    /// Lane-rate basis summary in config order.
    pub basis: Vec<LaneRateBasis>,
    /// Triggered `ACTION:` lines.
    pub actions: Vec<PaceAction>,
}

/// Extract sorted, deduplicated `(Point, matched_meter_id)` observations for `cfg` from one stream.
fn extract_stream_points(stream: &[Sample], cfg: &BucketConfig, now: i64) -> Vec<(Point, String)> {
    let mut pts: Vec<(Point, String)> = Vec::new();
    for s in stream {
        if s.provider != cfg.provider || s.status != Status::Ok || s.ts > now {
            continue;
        }
        // Prefer exact `meter_id`, then aliases in config order.
        let meter = s
            .meter(&cfg.meter_id)
            .or_else(|| cfg.meter_aliases.iter().find_map(|alias| s.meter(alias)));
        if let Some(m) = meter {
            pts.push((
                Point {
                    ts: s.ts,
                    value: m.used_pct,
                    resets_at: m.resets_at,
                },
                m.id.clone(),
            ));
        }
    }
    pts.sort_by_key(|(p, _)| p.ts);
    // Keep the newest record for identical timestamps.
    let mut deduped: Vec<(Point, String)> = Vec::with_capacity(pts.len());
    for item in pts {
        if let Some(last) = deduped.last_mut() {
            if last.0.ts == item.0.ts {
                *last = item;
                continue;
            }
        }
        deduped.push(item);
    }
    deduped
}

/// Integrate working lane-hours for `bucket_name` over `[start, end]` from sorted `samples`.
fn integrate_lane_hours(
    lanes: &LanesInput,
    bucket_name: &str,
    start: i64,
    end: i64,
) -> Option<(f64, i64)> {
    if lanes.samples.len() < 2 || end <= start {
        return None;
    }
    let mut pts: Vec<(i64, f64)> = lanes
        .samples
        .iter()
        .filter(|s| s.ts <= end)
        .filter_map(|s| {
            s.lanes
                .get(bucket_name)
                .copied()
                .map(|l| (s.ts, l.max(0.0)))
        })
        .collect();
    pts.sort_by_key(|(ts, _)| *ts);
    let first_inside = pts.iter().position(|(ts, _)| *ts > start)?;
    let from = first_inside.saturating_sub(1);
    let series = &pts[from..];
    if series.len() < 2 {
        return None;
    }
    let mut lane_secs = 0.0;
    for pair in series.windows(2) {
        let (t0, l0) = pair[0];
        let (t1, l1) = pair[1];
        let a = t0.max(start);
        let b = t1.min(end);
        if b > a {
            lane_secs += 0.5 * (l0 + l1) * (b - a) as f64;
        }
    }
    let covered = series.last()?.0.min(end) - series[0].0.max(start);
    if covered < 60 {
        return None;
    }
    Some((lane_secs / 3_600.0, covered))
}

/// Resolve a bucket's burn rate from per-host streams, requiring at least `min_burn_covered_secs`.
fn resolve_burn(
    per_stream_points: &[Vec<Point>],
    now: i64,
    window_secs: i64,
    min_covered_secs: i64,
    stale_limit_secs: i64,
) -> Option<burn::Burn> {
    // Prefer the freshest single host stream that meets the coverage threshold so two hosts with
    // slight clock/rounding jitter do not inflate burn when interleaved.
    let mut best_single: Option<(i64, burn::Burn)> = None;
    for pts in per_stream_points {
        let Some(last) = pts.last() else {
            continue;
        };
        if now - last.ts > stale_limit_secs {
            continue;
        }
        if let Some(b) = burn::burn(pts, now, "pace", window_secs) {
            if b.covered_secs >= min_covered_secs {
                let take = match best_single {
                    None => true,
                    Some((best_ts, best_b)) => {
                        last.ts > best_ts
                            || (last.ts == best_ts && b.covered_secs > best_b.covered_secs)
                    }
                };
                if take {
                    best_single = Some((last.ts, b));
                }
            }
        }
    }
    if let Some((_, b)) = best_single {
        return Some(b);
    }

    // Fall back to the merged stream if no single host alone covered `min_covered_secs`.
    let mut merged: Vec<Point> = per_stream_points
        .iter()
        .flat_map(|pts| pts.iter().copied())
        .collect();
    merged.sort_by_key(|p| p.ts);
    let mut deduped: Vec<Point> = Vec::with_capacity(merged.len());
    for p in merged {
        if let Some(last) = deduped.last_mut() {
            if last.ts == p.ts {
                *last = p;
                continue;
            }
        }
        deduped.push(p);
    }
    burn::burn(&deduped, now, "pace", window_secs).filter(|b| b.covered_secs >= min_covered_secs)
}

/// Resolve the lane rate `b_i` and its basis (`measured` vs `ASSUMED`) for one bucket.
fn resolve_lane_rate(
    cfg: &BucketConfig,
    lanes: Option<&LanesInput>,
    per_stream_points: &[Vec<Point>],
    now: i64,
    min_covered_secs: i64,
    stale_limit_secs: i64,
) -> LaneRateBasis {
    if let Some(lanes_in) = lanes {
        if let Some(info) = lanes_in.buckets.get(&cfg.name) {
            if let Some(rate) = info.measured_lane_rate {
                if rate.is_finite() && rate > 1e-9 {
                    return LaneRateBasis {
                        bucket: cfg.name.clone(),
                        lane_rate: rate,
                        assumed: false,
                        measured_hours: info.measured_hours,
                        measured_lanes: info.measured_lanes.or(Some(info.active_lanes)),
                    };
                }
            }
        }

        // Try deriving b_i from trailing lane-count history (up to 24h).
        if let Some((lane_hours, covered)) =
            integrate_lane_hours(lanes_in, &cfg.name, now - 86_400, now)
        {
            if covered >= min_covered_secs && lane_hours > 1e-6 {
                if let Some(b) = resolve_burn(
                    per_stream_points,
                    now,
                    covered,
                    min_covered_secs,
                    stale_limit_secs,
                ) {
                    if b.used > 1e-6 {
                        let rate = b.used / lane_hours;
                        let hours = covered as f64 / 3_600.0;
                        return LaneRateBasis {
                            bucket: cfg.name.clone(),
                            lane_rate: rate,
                            assumed: false,
                            measured_hours: Some(hours),
                            measured_lanes: Some(lane_hours / hours),
                        };
                    }
                }
            }
        }
    }

    LaneRateBasis {
        bucket: cfg.name.clone(),
        lane_rate: cfg.default_lane_rate,
        assumed: true,
        measured_hours: None,
        measured_lanes: None,
    }
}

/// Build a full [`PaceReport`] from one or more host history streams, config and optional lane counts.
pub fn build(
    history_streams: &[Vec<Sample>],
    config: &PaceConfig,
    lanes: Option<&LanesInput>,
    now: i64,
) -> PaceReport {
    struct FreshEntry {
        cfg_idx: usize,
        bucket: Bucket,
        sampled_at: i64,
        age_secs: i64,
        resets_at: i64,
        matched_meter_id: String,
        actual_pct_per_hour: Option<f64>,
        burn_covered_secs: Option<i64>,
    }

    let mut fresh_entries: Vec<FreshEntry> = Vec::new();
    let mut stale_rows: HashMap<usize, BucketReport> = HashMap::new();
    let mut basis_list: Vec<LaneRateBasis> = Vec::with_capacity(config.buckets.len());

    for (idx, bcfg) in config.buckets.iter().enumerate() {
        let extracted: Vec<Vec<(Point, String)>> = history_streams
            .iter()
            .map(|s| extract_stream_points(s, bcfg, now))
            .collect();
        let per_stream_pts: Vec<Vec<Point>> = extracted
            .iter()
            .map(|v| v.iter().map(|(p, _)| *p).collect())
            .collect();

        let basis = resolve_lane_rate(
            bcfg,
            lanes,
            &per_stream_pts,
            now,
            config.min_burn_covered_secs,
            config.stale_limit_secs,
        );
        basis_list.push(basis.clone());

        // Newest reading across all hosts wins.
        let latest = extracted
            .iter()
            .filter_map(|v| v.last())
            .max_by_key(|(p, _)| p.ts)
            .cloned();

        let Some((latest_pt, matched_id)) = latest else {
            stale_rows.insert(
                idx,
                BucketReport {
                    name: bcfg.name.clone(),
                    provider: bcfg.provider.clone(),
                    meter_id: bcfg.meter_id.clone(),
                    account: bcfg.account.clone(),
                    state: BucketState::Stale,
                    sampled_at: None,
                    age_secs: None,
                    used_pct: None,
                    left_pct: None,
                    resets_at: None,
                    day6_at: None,
                    hours_to_day6: None,
                    lane_cap: bcfg.lane_cap,
                    lane_rate: basis.lane_rate,
                    lane_rate_assumed: basis.assumed,
                    deadline: None,
                    jog_share: None,
                    actual_pct_per_hour: None,
                    burn_covered_secs: None,
                    actual_lanes: None,
                    ratio: None,
                    empty_at: None,
                },
            );
            continue;
        };

        let age = now - latest_pt.ts;
        let resets_at = latest_pt.resets_at;
        let is_stale = age > config.stale_limit_secs || resets_at.is_none_or(|r| r <= now);

        if is_stale {
            let margin_secs = (bcfg.margin_hours.unwrap_or(config.margin_hours) * 3_600.0) as i64;
            stale_rows.insert(
                idx,
                BucketReport {
                    name: bcfg.name.clone(),
                    provider: bcfg.provider.clone(),
                    meter_id: matched_id,
                    account: bcfg.account.clone(),
                    state: BucketState::Stale,
                    sampled_at: Some(latest_pt.ts),
                    age_secs: Some(age),
                    used_pct: Some(latest_pt.value),
                    left_pct: Some((100.0 - latest_pt.value).max(0.0)),
                    resets_at,
                    day6_at: resets_at.map(|r| r - margin_secs),
                    hours_to_day6: resets_at.map(|r| (r - margin_secs - now) as f64 / 3_600.0),
                    lane_cap: bcfg.lane_cap,
                    lane_rate: basis.lane_rate,
                    lane_rate_assumed: basis.assumed,
                    deadline: None,
                    jog_share: None,
                    actual_pct_per_hour: None,
                    burn_covered_secs: None,
                    actual_lanes: None,
                    ratio: None,
                    empty_at: None,
                },
            );
            continue;
        }

        let resets_at = resets_at.unwrap();
        let hours_to_reset = ((resets_at - now) as f64 / 3_600.0).max(0.0);
        let margin_hours = bcfg.margin_hours.unwrap_or(config.margin_hours);

        let override_burn = lanes
            .and_then(|l| l.buckets.get(&bcfg.name))
            .and_then(|info| info.actual_burn_pct_per_hour)
            .filter(|v| v.is_finite() && *v >= 0.0);

        let (actual_pct_per_hour, burn_covered_secs) = if let Some(b_ov) = override_burn {
            (Some(b_ov), None)
        } else if let Some(b) = resolve_burn(
            &per_stream_pts,
            now,
            config.burn_window_secs,
            config.min_burn_covered_secs,
            config.stale_limit_secs,
        ) {
            (Some(b.per_hour), Some(b.covered_secs))
        } else {
            (None, None)
        };

        fresh_entries.push(FreshEntry {
            cfg_idx: idx,
            bucket: Bucket {
                name: bcfg.name.clone(),
                lane_rate: basis.lane_rate,
                used_pct: latest_pt.value,
                hours_to_reset,
                margin_hours,
                lane_cap: bcfg.lane_cap,
                work_classes: bcfg.work_classes.clone(),
            },
            sampled_at: latest_pt.ts,
            age_secs: age,
            resets_at,
            matched_meter_id: matched_id,
            actual_pct_per_hour,
            burn_covered_secs,
        });
    }

    let fresh_buckets: Vec<Bucket> = fresh_entries.iter().map(|e| e.bucket.clone()).collect();
    let (jobs, _) = jog::jobs_for(&fresh_buckets);
    let jog_prof = jog::jog_profile(&jobs);
    let jog_target_now = jog_prof.target_now();
    let splits = jog::split_now(&fresh_buckets, jog_target_now);
    let split_by_name: HashMap<String, BucketSplit> = splits
        .iter()
        .map(|s| (s.bucket.clone(), s.clone()))
        .collect();
    let jog_share_lanes: HashMap<String, f64> =
        splits.iter().map(|s| (s.bucket.clone(), s.lanes)).collect();

    let mut actual_lanes_map: HashMap<String, f64> = HashMap::new();
    let mut actual_total_lanes = 0.0;
    for e in &fresh_entries {
        if let Some(pct_h) = e.actual_pct_per_hour {
            let lanes_val = if e.bucket.lane_rate > 1e-9 {
                pct_h / e.bucket.lane_rate
            } else {
                0.0
            };
            actual_lanes_map.insert(e.bucket.name.clone(), lanes_val);
            actual_total_lanes += lanes_val;
        }
    }

    let pick_res = jog::pick(
        &fresh_buckets,
        &config.default_work_class,
        &actual_lanes_map,
        Some(&jog_share_lanes),
    );
    let gap = jog::gap_ceiling(&fresh_buckets, actual_total_lanes);
    let floor = jog::finish_floor(&fresh_buckets);
    let jog_ratio = if jog_target_now > 1e-9 {
        actual_total_lanes / jog_target_now
    } else {
        0.0
    };

    // Assemble per-bucket rows in config order.
    let mut fresh_rows: HashMap<usize, BucketReport> = HashMap::new();
    for e in fresh_entries {
        let bcfg = &config.buckets[e.cfg_idx];
        let dr = jog::deadline_rate(&e.bucket);
        let share = split_by_name.get(&e.bucket.name).cloned();
        let actual_lanes = e.actual_pct_per_hour.map(|p| {
            if e.bucket.lane_rate > 1e-9 {
                p / e.bucket.lane_rate
            } else {
                0.0
            }
        });
        let ratio = match (e.actual_pct_per_hour, &share) {
            (Some(act), Some(sh)) if sh.pct_per_hour > 1e-9 => Some(act / sh.pct_per_hour),
            _ => None,
        };
        let state = if dr.is_done {
            BucketState::Done
        } else if dr.is_late {
            BucketState::Late
        } else if let Some(r) = ratio {
            if r < config.on_ratio_min {
                BucketState::Under
            } else if r > config.on_ratio_max {
                BucketState::Over
            } else {
                BucketState::On
            }
        } else {
            BucketState::On
        };
        let empty_at = match (state, e.actual_pct_per_hour) {
            (BucketState::Over, Some(act)) if act > 1e-6 && dr.remaining_pct > 1e-6 => {
                let secs = ((dr.remaining_pct / act) * 3_600.0).round() as i64;
                let at = now + secs;
                (at < e.resets_at).then_some(at)
            }
            _ => None,
        };
        let margin_secs = (e.bucket.margin_hours * 3_600.0).round() as i64;
        let day6_at = e.resets_at - margin_secs;

        fresh_rows.insert(
            e.cfg_idx,
            BucketReport {
                name: bcfg.name.clone(),
                provider: bcfg.provider.clone(),
                meter_id: e.matched_meter_id,
                account: bcfg.account.clone(),
                state,
                sampled_at: Some(e.sampled_at),
                age_secs: Some(e.age_secs),
                used_pct: Some(e.bucket.used_pct),
                left_pct: Some(dr.remaining_pct),
                resets_at: Some(e.resets_at),
                day6_at: Some(day6_at),
                hours_to_day6: Some(dr.hours_to_day6),
                lane_cap: bcfg.lane_cap,
                lane_rate: e.bucket.lane_rate,
                lane_rate_assumed: basis_list[e.cfg_idx].assumed,
                deadline: Some(dr),
                jog_share: share,
                actual_pct_per_hour: e.actual_pct_per_hour,
                burn_covered_secs: e.burn_covered_secs,
                actual_lanes,
                ratio,
                empty_at,
            },
        );
    }

    let stale_count = stale_rows.len();
    let partial = stale_count > 0;
    let mut rows = Vec::with_capacity(config.buckets.len());
    for idx in 0..config.buckets.len() {
        if let Some(r) = fresh_rows.remove(&idx) {
            rows.push(r);
        } else if let Some(r) = stale_rows.remove(&idx) {
            rows.push(r);
        }
    }

    // Derive ACTION: lines from the exact same numbers.
    let mut actions = Vec::new();
    if let Some(ref picked) = pick_res.bucket {
        if pick_res.deficit_lanes >= config.pick_action_min_deficit - 1e-9 {
            actions.push(PaceAction {
                kind: "quota_pick".into(),
                detail: format!(
                    "{}={picked} deficit=+{:.1} lanes",
                    pick_res.work_class, pick_res.deficit_lanes
                ),
            });
        }
    }
    if gap.ratio > 1.0 + 1e-9 {
        let when = match (&gap.binding_bucket, gap.binding_hours) {
            (Some(b), Some(h)) => {
                let ts = now + (h * 3_600.0).round() as i64;
                format!(" before {b} reset {}", human_local_date(ts))
            }
            _ => String::new(),
        };
        actions.push(PaceAction {
            kind: "quota_gap".into(),
            detail: format!("ratio={:.2} dark={:.1}h{when}", gap.ratio, gap.dark_hours),
        });
    }
    for row in &rows {
        if row.state == BucketState::Late {
            let left = row.left_pct.map(fmt_pct).unwrap_or_else(|| "?".into());
            let day6 = row
                .day6_at
                .map(human_local_date)
                .unwrap_or_else(|| "?".into());
            let spill = row
                .deadline
                .as_ref()
                .map(|d| format!(" spill={:.1} lane-h", d.day7_spill_lane_hours))
                .unwrap_or_default();
            actions.push(PaceAction {
                kind: "quota_late".into(),
                detail: format!("bucket={} left={left}% day6={day6}{spill}", row.name),
            });
        }
    }

    PaceReport {
        now,
        now_iso: rfc3339_utc(now),
        partial,
        stale_buckets: stale_count,
        actual_total_lanes,
        pick: pick_res,
        gap,
        floor,
        jog: jog_prof,
        jog_target_now,
        jog_ratio,
        buckets: rows,
        basis: basis_list,
        actions,
    }
}

fn fmt_pct(v: f64) -> String {
    if (v - v.round()).abs() < 0.005 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.2}")
    }
}

fn fmt_compact(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.1}")
    }
}

/// Render the `PACE:` block (and any triggered `ACTION:` lines) for `--lines`.
pub fn render_lines(rep: &PaceReport) -> String {
    let mut lines: Vec<String> = Vec::new();
    let partial_suffix = if rep.partial { " | partial" } else { "" };

    // 1. PACE: pick
    let mut pick_line = match &rep.pick.bucket {
        Some(name) => {
            let cap_tag = if rep.pick.at_cap { " at cap" } else { "" };
            let until = rep
                .pick
                .until_hours
                .map(|h| {
                    let ts = rep.now + (h * 3_600.0).round() as i64;
                    format!(" until {}", human_local_date(ts))
                })
                .unwrap_or_default();
            format!(
                "PACE: pick {}={name} deficit=+{:.1} lanes (needs {:.1}{cap_tag}, has {:.1}){until}",
                rep.pick.work_class,
                rep.pick.deficit_lanes,
                rep.pick.needs_lanes,
                rep.pick.has_lanes
            )
        }
        None => format!("PACE: pick {}=none", rep.pick.work_class),
    };
    if !rep.pick.full.is_empty() {
        pick_line.push_str(&format!(" | full: {}", rep.pick.full.join(", ")));
    }
    if !rep.pick.empty.is_empty() {
        pick_line.push_str(&format!(" | empty: {}", rep.pick.empty.join(", ")));
    }
    pick_line.push_str(partial_suffix);
    lines.push(pick_line);

    // 2. PACE: gap
    let binding_str = match (&rep.gap.binding_bucket, rep.gap.binding_hours) {
        (Some(b), Some(h)) => {
            let ts = rep.now + (h * 3_600.0).round() as i64;
            format!(" (binding: {b} reset {})", human_local_date(ts))
        }
        _ => String::new(),
    };
    let next_reset_str = match (&rep.gap.next_reset_bucket, rep.gap.next_reset_hours) {
        (Some(b), Some(h)) => {
            let ts = rep.now + (h * 3_600.0).round() as i64;
            format!(
                " | next-reset ratio={:.2} gap-rate={:.1} ({b} reset {})",
                rep.gap.next_reset_ratio,
                rep.gap.next_reset_gap_rate,
                human_local_date(ts)
            )
        }
        _ => String::new(),
    };
    let dark_str = if rep.gap.dark_hours > 0.05 {
        format!(" dark={:.1}h", rep.gap.dark_hours)
    } else {
        String::new()
    };
    lines.push(format!(
        "PACE: gap ratio={:.2} burn={:.1} lanes ceiling={:.1}{binding_str}{dark_str}{next_reset_str}{partial_suffix}",
        rep.gap.ratio, rep.actual_total_lanes, rep.gap.ceiling_lanes
    ));

    // 3. PACE: jog
    let next_step_str = match rep.jog.next_step() {
        Some((h, lanes)) => {
            let ts = rep.now + (h * 3_600.0).round() as i64;
            format!("{lanes:.2} lanes at {}", human_local_date(ts))
        }
        None => "none in horizon".to_string(),
    };
    lines.push(format!(
        "PACE: jog ratio={:.2} burn={:.1} lanes target={:.1} | band floor={:.1} ceiling={:.1} | next step: {next_step_str}{partial_suffix}",
        rep.jog_ratio,
        rep.actual_total_lanes,
        rep.jog_target_now,
        rep.floor.floor_lanes,
        rep.gap.ceiling_lanes
    ));

    // 4..4+N. PACE: bucket <name> ...
    for row in &rep.buckets {
        let line = match row.state {
            BucketState::Stale => match row.age_secs {
                Some(age) => format!(
                    "PACE: bucket {} STALE age={} (exceeds stale limit)",
                    row.name,
                    human_duration(age)
                ),
                None => format!("PACE: bucket {} STALE missing (no samples)", row.name),
            },
            BucketState::Done => {
                let used = fmt_pct(row.used_pct.unwrap_or(100.0));
                let reset = row
                    .resets_at
                    .map(human_local_date)
                    .unwrap_or_else(|| "unknown".into());
                format!("PACE: bucket {} DONE used={used}% reset={reset}", row.name)
            }
            state => {
                let used = fmt_pct(row.used_pct.unwrap_or(0.0));
                let left = fmt_pct(row.left_pct.unwrap_or(0.0));
                let day6_ts = row
                    .day6_at
                    .map(human_local_date)
                    .unwrap_or_else(|| "unknown".into());
                let d6_h = row.hours_to_day6.unwrap_or(0.0);
                let dr = row.deadline.as_ref();
                let need_pct = dr.map(|d| d.pct_per_hour).unwrap_or(0.0);
                let need_lanes = dr.map(|d| d.lanes).unwrap_or(0.0);
                let cap_str = match (state, row.lane_cap) {
                    (BucketState::Late, Some(c)) => format!(" cap={}", fmt_compact(c)),
                    _ => String::new(),
                };
                let jog_pct = row
                    .jog_share
                    .as_ref()
                    .map(|s| s.pct_per_hour)
                    .unwrap_or(0.0);
                let actual_str = match row.actual_pct_per_hour {
                    Some(v) => format!("{v:.2}%/h"),
                    None => "n/a".into(),
                };
                let ratio_str = match row.ratio {
                    Some(v) => format!("{v:.1}x"),
                    None => "n/a".into(),
                };
                let spill_str = dr
                    .filter(|d| d.day7_spill_lane_hours > 0.05)
                    .map(|d| format!(" spill={:.1} lane-h into day 7", d.day7_spill_lane_hours))
                    .unwrap_or_default();
                let waste_str = dr
                    .filter(|d| d.expected_waste_lane_hours > 0.05)
                    .map(|d| format!(" waste={:.1} lane-h", d.expected_waste_lane_hours))
                    .unwrap_or_default();
                let empty_str = row
                    .empty_at
                    .map(|ts| format!(" empty-at={}", human_local_date(ts)))
                    .unwrap_or_default();
                format!(
                    "PACE: bucket {} {} used={used}% left={left}% day6={day6_ts} ({d6_h:.1}h) need={need_pct:.2}%/h={need_lanes:.1} lanes{cap_str} jog={jog_pct:.2}%/h actual={actual_str} ratio={ratio_str}{spill_str}{waste_str}{empty_str}",
                    row.name,
                    state.as_str()
                )
            }
        };
        lines.push(line);
    }

    // Last PACE line: PACE: basis
    let basis_parts: Vec<String> = rep
        .basis
        .iter()
        .map(|b| {
            if b.assumed {
                format!("{}={:.2} (ASSUMED)", b.bucket, b.lane_rate)
            } else {
                let h = b
                    .measured_hours
                    .map(fmt_compact)
                    .unwrap_or_else(|| "?".into());
                let l = b
                    .measured_lanes
                    .map(fmt_compact)
                    .unwrap_or_else(|| "?".into());
                format!("{}={:.2} (measured {h}h, {l} lanes)", b.bucket, b.lane_rate)
            }
        })
        .collect();
    let sample_status = if rep.partial {
        format!("samples partial ({} stale)", rep.stale_buckets)
    } else {
        "samples fresh".to_string()
    };
    lines.push(format!(
        "PACE: basis lane-rate {} | {sample_status}",
        basis_parts.join(" ")
    ));

    // Triggered ACTION: lines
    for act in &rep.actions {
        lines.push(format!("ACTION: {} {}", act.kind, act.detail));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Meter;
    use crate::pace_config::BucketLaneInfo;
    use crate::timefmt::parse_iso8601;

    fn sample(provider: &str, ts: i64, meters: Vec<(&str, f64, Option<i64>)>) -> Sample {
        let mut s = Sample::new(provider, ts, Status::Ok);
        for (id, used_pct, resets_at) in meters {
            s.meters.push(Meter {
                id: id.into(),
                label: id.into(),
                used_pct,
                resets_at,
                window_mins: Some(10_080),
            });
        }
        s
    }

    // Test 1: Regression, Antigravity Gemini at the day-6 mark.
    // Readings 94.02 then 93.48 an hour apart, reset 26.44h out, cap 4.
    // Expect: burn <= 0.3%/h (dip is NOT a reset), state LATE, need 2.67%/h,
    // pick is agy-gemini, and NO output contains "cut".
    #[test]
    fn test_1_regression_agy_gemini_dip_at_day6_mark() {
        // Pin clock to Dec 20, 2026 10:07:00 EST (15:07:00 UTC).
        let now = parse_iso8601("2026-12-20T15:07:00Z").unwrap();
        let reset = now + (26.44 * 3_600.0_f64).round() as i64;
        let t_923 = now - 44 * 60; // 9:23am ET
        let t_823 = t_923 - 3_600; // 8:23am ET
        let t_723 = t_823 - 3_600; // 7:23am ET

        let history = vec![
            sample("agy", t_723, vec![("agy:weekly", 93.77, Some(reset))]),
            sample("agy", t_823, vec![("agy:weekly", 94.02, Some(reset))]),
            sample("agy", t_923, vec![("agy:weekly", 93.48, Some(reset))]),
        ];

        let mut cfg = PaceConfig::default_standard();
        cfg.buckets.retain(|b| b.name == "agy-gemini");

        let rep = build(&[history], &cfg, None, now);
        let row = &rep.buckets[0];
        let actual_burn = row.actual_pct_per_hour.expect("2h covered >= 30m");
        assert!(
            actual_burn <= 0.3,
            "dip must not be treated as reset; got burn {actual_burn}"
        );
        assert_eq!(row.state, BucketState::Late);
        let dr = row.deadline.as_ref().unwrap();
        assert!(
            (dr.pct_per_hour - 2.67).abs() < 0.02,
            "need={}",
            dr.pct_per_hour
        );
        assert_eq!(rep.pick.bucket.as_deref(), Some("agy-gemini"));

        let text = render_lines(&rep);
        assert!(
            !text.to_lowercase().contains("cut"),
            "output must never say 'cut':\n{text}"
        );

        // Also verify a 16-minute short segment cannot produce a ratio (coverage < 30m).
        let short_hist = vec![
            sample(
                "agy",
                now - 20 * 60,
                vec![("agy:weekly", 94.02, Some(reset))],
            ),
            sample(
                "agy",
                now - 4 * 60,
                vec![("agy:weekly", 95.02, Some(reset))],
            ),
        ];
        let rep_short = build(&[short_hist], &cfg, None, now);
        assert_eq!(rep_short.buckets[0].actual_pct_per_hour, None);
        assert_eq!(rep_short.buckets[0].ratio, None);
    }

    // Test 9: Multi-host merging: same login from two hosts yields one bucket line;
    // a stale host does not hide a fresh one; a stale-only bucket prints STALE and marks
    // totals `partial`.
    #[test]
    fn test_9_multi_host_merging_and_stale_handling() {
        let now = parse_iso8601("2026-12-20T15:07:00Z").unwrap();
        let claude_reset = now + (133.88 * 3_600.0_f64).round() as i64;
        let codex_reset = now + (157.01 * 3_600.0_f64).round() as i64;

        // Host A has fresh claude samples (1h apart) and very stale codex (208h old).
        let host_a = vec![
            sample(
                "claude",
                now - 7_200,
                vec![("weekly_all", 36.66, Some(claude_reset))],
            ),
            sample(
                "claude",
                now - 600,
                vec![("weekly_all", 38.0, Some(claude_reset))],
            ),
            sample(
                "codex",
                now - 208 * 3_600,
                vec![("codex:weekly", 10.0, Some(codex_reset))],
            ),
        ];
        // Host B also samples the same claude login (stale 50h ago) — must NOT hide host A!
        let host_b = vec![sample(
            "claude",
            now - 50 * 3_600,
            vec![("weekly_all", 20.0, Some(claude_reset))],
        )];

        let mut cfg = PaceConfig::default_standard();
        cfg.buckets
            .retain(|b| b.name == "claude" || b.name == "codex");

        let rep = build(&[host_a, host_b], &cfg, None, now);
        assert_eq!(rep.buckets.len(), 2);
        // Only ONE claude line, and it took the fresh 38% from host A.
        assert_eq!(rep.buckets[0].name, "claude");
        assert_ne!(rep.buckets[0].state, BucketState::Stale);
        assert_eq!(rep.buckets[0].used_pct, Some(38.0));
        // Codex is stale-only -> STALE, and report is partial.
        assert_eq!(rep.buckets[1].name, "codex");
        assert_eq!(rep.buckets[1].state, BucketState::Stale);
        assert!(rep.partial);

        let text = render_lines(&rep);
        let pace_lines: Vec<&str> = text.lines().filter(|l| l.starts_with("PACE:")).collect();
        assert_eq!(pace_lines.len(), 6); // pick, gap, jog, claude, codex, basis
        assert!(
            pace_lines[0].contains("partial"),
            "pick line: {}",
            pace_lines[0]
        );
        assert!(
            pace_lines[1].contains("partial"),
            "gap line: {}",
            pace_lines[1]
        );
        assert!(
            pace_lines[2].contains("partial"),
            "jog line: {}",
            pace_lines[2]
        );
        assert!(
            pace_lines[4].contains("STALE"),
            "codex line: {}",
            pace_lines[4]
        );
        assert_eq!(
            pace_lines
                .iter()
                .filter(|l| l.contains("bucket claude "))
                .count(),
            1
        );
    }

    // Test 10: Golden output of the eight-line PACE: block for the four-bucket reference fixture,
    // including the ASSUMED markers.
    #[test]
    fn test_10_golden_eight_line_pace_block() {
        let now = parse_iso8601("2026-12-20T15:07:00Z").unwrap(); // Dec 20 10:07am EST
        let r_gem = now + (26.44 * 3_600.0_f64).round() as i64;
        let r_3p = now + (37.11 * 3_600.0_f64).round() as i64;
        let r_cl = now + (133.88 * 3_600.0_f64).round() as i64;
        let r_cx = now + (157.01 * 3_600.0_f64).round() as i64;

        let history = vec![
            sample(
                "agy",
                now - 3 * 3_600,
                vec![
                    ("agy:weekly", 93.24, Some(r_gem)),
                    ("3p:weekly", 100.0, Some(r_3p)),
                ],
            ),
            sample(
                "agy",
                now,
                vec![
                    ("agy:weekly", 93.48, Some(r_gem)),
                    ("3p:weekly", 100.0, Some(r_3p)),
                ],
            ),
            sample(
                "claude",
                now - 3 * 3_600,
                vec![("weekly_all", 36.0, Some(r_cl))],
            ),
            sample("claude", now, vec![("weekly_all", 38.0, Some(r_cl))]),
            sample(
                "codex",
                now - 3 * 3_600,
                vec![("codex:weekly", 7.0, Some(r_cx))],
            ),
            sample("codex", now, vec![("codex:weekly", 14.0, Some(r_cx))]),
        ];

        let cfg = PaceConfig::default_standard();
        let mut lanes = LanesInput::default();
        lanes.buckets.insert(
            "claude".into(),
            BucketLaneInfo {
                active_lanes: 2.0,
                measured_lane_rate: Some(0.33),
                measured_hours: Some(3.0),
                measured_lanes: Some(2.0),
                actual_burn_pct_per_hour: None,
            },
        );
        lanes.buckets.insert(
            "codex".into(),
            BucketLaneInfo {
                active_lanes: 5.0,
                measured_lane_rate: Some(0.47),
                measured_hours: Some(3.0),
                measured_lanes: Some(5.0),
                actual_burn_pct_per_hour: None,
            },
        );

        let rep = build(&[history], &cfg, Some(&lanes), now);
        assert!(!rep.partial);
        let text = render_lines(&rep);
        let pace_lines: Vec<&str> = text.lines().filter(|l| l.starts_with("PACE:")).collect();
        assert_eq!(pace_lines.len(), 8, "expected 8 PACE lines:\n{text}");

        // Line 1: pick
        assert!(
            pace_lines[0].starts_with(
                "PACE: pick lane=agy-gemini deficit=+3.6 lanes (needs 4.0 at cap, has 0.4) until "
            ),
            "line 0: {}",
            pace_lines[0]
        );
        assert!(pace_lines[0].contains("| full: claude, codex | empty: agy-3p"));

        // Line 2: gap
        assert!(
            pace_lines[1].starts_with(
                "PACE: gap ratio=0.96 burn=7.4 lanes ceiling=7.7 (binding: claude reset "
            ),
            "line 1: {}",
            pace_lines[1]
        );
        assert!(pace_lines[1].contains("| next-reset ratio=0.48 gap-rate=15.3 (agy-gemini reset "));

        // Line 3: jog
        assert_eq!(
            pace_lines[2],
            "PACE: jog ratio=1.05 burn=7.4 lanes target=7.0 | band floor=3.0 ceiling=7.7 | next step: none in horizon"
        );

        // Line 4: agy-gemini LATE
        assert!(
            pace_lines[3].starts_with("PACE: bucket agy-gemini LATE used=93.48% left=6.52% day6="),
            "line 3: {}",
            pace_lines[3]
        );
        assert!(pace_lines[3].contains("(2.4h) need=2.67%/h=13.4 lanes cap=4 jog=0.80%/h actual=0.08%/h ratio=0.1x spill=22.8 lane-h into day 7"));

        // Line 5: agy-3p DONE
        assert!(
            pace_lines[4].starts_with("PACE: bucket agy-3p DONE used=100% reset="),
            "line 4: {}",
            pace_lines[4]
        );

        // Line 6: claude (ratio 1.2x -> ON under 0.8..=1.25 rule)
        assert!(
            pace_lines[5].starts_with("PACE: bucket claude ON used=38% left=62% day6="),
            "line 5: {}",
            pace_lines[5]
        );
        assert!(
            pace_lines[5]
                .contains("(109.9h) need=0.56%/h=1.7 lanes jog=0.56%/h actual=0.67%/h ratio=1.2x"),
            "line 5: {}",
            pace_lines[5]
        );

        // Line 7: codex OVER with empty-at
        assert!(
            pace_lines[6].starts_with("PACE: bucket codex OVER used=14% left=86% day6="),
            "line 6: {}",
            pace_lines[6]
        );
        assert!(
            pace_lines[6].contains(
                "(133.0h) need=0.65%/h=1.4 lanes jog=0.64%/h actual=2.33%/h ratio=3.7x empty-at="
            ),
            "line 6: {}",
            pace_lines[6]
        );

        // Line 8: basis with ASSUMED markers
        assert_eq!(
            pace_lines[7],
            "PACE: basis lane-rate agy-gemini=0.20 (ASSUMED) agy-3p=0.50 (ASSUMED) claude=0.33 (measured 3h, 2 lanes) codex=0.47 (measured 3h, 5 lanes) | samples fresh"
        );

        // Triggered actions: quota_pick + quota_late (no quota_gap since 0.96 <= 1.0)
        assert!(text.contains("ACTION: quota_pick lane=agy-gemini deficit=+3.6 lanes"));
        assert!(text.contains("ACTION: quota_late bucket=agy-gemini left=6.52%"));
        assert!(!text.contains("ACTION: quota_gap"));
    }
}
