//! Pure multi-bucket quota pacing mathematics (no I/O).
//!
//! Models weekly subscription allowances ("buckets") with staggered resets and a day-6 finish
//! deadline (reset minus margin, typically 24 hours). All cross-bucket arithmetic converts
//! percentage points into a common unit of **lane-hours** using each bucket's lane rate `b_i`
//! (percentage points burned per lane-hour).
//!
//! Provides:
//! - [`deadline_rate`]: per-bucket rate to finish by the day-6 mark (with day-7 spill and
//!   expected waste when capped or past day 6).
//! - [`pick`]: which eligible bucket should receive the next agent for a given work class.
//! - [`supply_steps`] and [`gap_ceiling`]: sustained no-gap ceiling (both closed-form and
//!   cap-aware earliest-reset-first simulation) and next-reset gap rate.
//! - [`finish_floor`]: minimum steady total burn rate that avoids under-burning any bucket.
//! - [`jobs_for`], [`jog_profile`] (capped lexicographically optimal flow form, Fujishige 1980 /
//!   Megiddo 1974), [`jog_profile_uncapped`] (Yao-Demers-Shenker 1995), and [`split_now`].

use serde::Serialize;
use std::collections::{HashMap, VecDeque};

/// Hours in one weekly quota cycle.
pub const WEEK_HOURS: f64 = 168.0;

/// Default day-6 finish margin before a weekly reset (24 hours, leaving day 7 as buffer).
pub const DEFAULT_MARGIN_HOURS: f64 = 24.0;

const EPS: f64 = 1e-9;

/// One weekly subscription allowance bucket, normalised to hours from `now`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bucket {
    /// Stable bucket name, e.g. `agy-gemini`, `agy-3p`, `claude`, `codex`.
    pub name: String,
    /// Percentage points burned per lane-hour (`b_i > 0`).
    pub lane_rate: f64,
    /// Current usage percentage (`0.0..=100.0`).
    pub used_pct: f64,
    /// Hours from `now` until the weekly reset (`R_i - now >= 0`).
    pub hours_to_reset: f64,
    /// Hours before reset that form the target deadline (`D_i = R_i - margin_hours`).
    pub margin_hours: f64,
    /// Maximum concurrent lanes allowed on this bucket (`None` means uncapped).
    pub lane_cap: Option<f64>,
    /// Work classes this bucket is allowed to serve (e.g. `lane`, `coord`, `review`).
    pub work_classes: Vec<String>,
}

impl Bucket {
    /// Full weekly capacity of this bucket in lane-hours (`100 / b_i`).
    pub fn size_lane_hours(&self) -> f64 {
        if self.lane_rate > EPS {
            100.0 / self.lane_rate
        } else {
            0.0
        }
    }

    /// Remaining usage percentage (`(100 - used_pct).max(0)`).
    pub fn remaining_pct(&self) -> f64 {
        (100.0 - self.used_pct).max(0.0)
    }

    /// Remaining work in lane-hours (`(100 - used_pct) / b_i`).
    pub fn remaining_lane_hours(&self) -> f64 {
        if self.lane_rate > EPS {
            self.remaining_pct() / self.lane_rate
        } else {
            0.0
        }
    }

    /// Hours from `now` until the day-6 deadline (`hours_to_reset - margin_hours`).
    /// May be negative when `now` is already inside day 7.
    pub fn hours_to_day6(&self) -> f64 {
        self.hours_to_reset - self.margin_hours
    }

    /// Whether this bucket can serve `work_class`.
    pub fn supports_work_class(&self, work_class: &str) -> bool {
        self.work_classes.iter().any(|c| c == work_class)
    }
}

/// One schedulable job representing one cycle (or day-7 spill) of a bucket.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    /// Owning bucket name.
    pub bucket: String,
    /// Cycle index: `0` for the current cycle, `1, 2, ...` for subsequent cycles.
    pub cycle: u32,
    /// `true` when this job holds overflow spilled into day 7 (due at the reset).
    pub is_day7: bool,
    /// Release time in hours from `now`.
    pub release: f64,
    /// Deadline in hours from `now`.
    pub deadline: f64,
    /// Total work in lane-hours.
    pub work: f64,
    /// Per-job lane cap (`None` if uncapped).
    pub cap: Option<f64>,
}

/// Per-bucket deadline calculation returned by [`deadline_rate`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeadlineRate {
    /// Bucket name.
    pub bucket: String,
    /// Remaining percentage points.
    pub remaining_pct: f64,
    /// Remaining work in lane-hours.
    pub remaining_lane_hours: f64,
    /// Hours until the day-6 mark (may be negative inside day 7).
    pub hours_to_day6: f64,
    /// Hours until the weekly reset.
    pub hours_to_reset: f64,
    /// Required percentage points per hour to meet the active deadline (`0.0` when done).
    pub pct_per_hour: f64,
    /// Required continuous lanes to meet the active deadline (`0.0` when done).
    pub lanes: f64,
    /// `true` when remaining work is zero.
    pub is_done: bool,
    /// `true` when past the day-6 mark with work remaining, or when `lanes` exceeds `lane_cap`.
    pub is_late: bool,
    /// Work reachable by the day-6 mark under `lane_cap` (in lane-hours).
    pub reachable_day6_lane_hours: f64,
    /// Work that spills into day 7 (reachable before reset under `lane_cap`, in lane-hours).
    pub day7_spill_lane_hours: f64,
    /// Continuous lanes needed during day 7 for the spilled work.
    pub day7_lanes: f64,
    /// Work that cannot be burned even at full cap before the reset (expected waste, lane-hours).
    pub expected_waste_lane_hours: f64,
}

/// Compute the per-bucket deadline rate, day-7 spill and expected waste.
pub fn deadline_rate(bucket: &Bucket) -> DeadlineRate {
    let rem_pct = bucket.remaining_pct();
    let rem_lh = bucket.remaining_lane_hours();
    let d = bucket.hours_to_day6();
    let r = bucket.hours_to_reset.max(0.0);

    if rem_pct <= EPS || rem_lh <= EPS {
        return DeadlineRate {
            bucket: bucket.name.clone(),
            remaining_pct: 0.0,
            remaining_lane_hours: 0.0,
            hours_to_day6: d,
            hours_to_reset: r,
            pct_per_hour: 0.0,
            lanes: 0.0,
            is_done: true,
            is_late: false,
            reachable_day6_lane_hours: 0.0,
            day7_spill_lane_hours: 0.0,
            day7_lanes: 0.0,
            expected_waste_lane_hours: 0.0,
        };
    }

    if d <= EPS {
        // Already past day-6 mark: deadline falls back to the reset itself.
        let pct_per_hour = if r > EPS { rem_pct / r } else { f64::INFINITY };
        let lanes = if r > EPS { rem_lh / r } else { f64::INFINITY };
        let max_before_reset = bucket.lane_cap.map(|c| c * r).unwrap_or(f64::INFINITY);
        let day7_spill = rem_lh.min(max_before_reset);
        let waste = (rem_lh - max_before_reset).max(0.0);
        let day7_lanes = if r > EPS { day7_spill / r } else { 0.0 };
        return DeadlineRate {
            bucket: bucket.name.clone(),
            remaining_pct: rem_pct,
            remaining_lane_hours: rem_lh,
            hours_to_day6: d,
            hours_to_reset: r,
            pct_per_hour,
            lanes,
            is_done: false,
            is_late: true,
            reachable_day6_lane_hours: 0.0,
            day7_spill_lane_hours: day7_spill,
            day7_lanes,
            expected_waste_lane_hours: waste,
        };
    }

    let pct_per_hour = rem_pct / d;
    let lanes = rem_lh / d;

    if let Some(cap) = bucket.lane_cap {
        if lanes > cap + EPS {
            let reachable = (cap * d).min(rem_lh);
            let overflow = (rem_lh - reachable).max(0.0);
            let day7_span = (r - d).max(0.0);
            let max_day7 = cap * day7_span;
            let spill = overflow.min(max_day7);
            let waste = (overflow - max_day7).max(0.0);
            let day7_lanes = if day7_span > EPS {
                spill / day7_span
            } else {
                0.0
            };
            return DeadlineRate {
                bucket: bucket.name.clone(),
                remaining_pct: rem_pct,
                remaining_lane_hours: rem_lh,
                hours_to_day6: d,
                hours_to_reset: r,
                pct_per_hour,
                lanes,
                is_done: false,
                is_late: true,
                reachable_day6_lane_hours: reachable,
                day7_spill_lane_hours: spill,
                day7_lanes,
                expected_waste_lane_hours: waste,
            };
        }
    }

    DeadlineRate {
        bucket: bucket.name.clone(),
        remaining_pct: rem_pct,
        remaining_lane_hours: rem_lh,
        hours_to_day6: d,
        hours_to_reset: r,
        pct_per_hour,
        lanes,
        is_done: false,
        is_late: false,
        reachable_day6_lane_hours: rem_lh,
        day7_spill_lane_hours: 0.0,
        day7_lanes: 0.0,
        expected_waste_lane_hours: 0.0,
    }
}

/// Recommendation for where to place the next agent of a given work class.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PickResult {
    /// Work class queried.
    pub work_class: String,
    /// Chosen bucket, if any eligible bucket has positive deficit.
    pub bucket: Option<String>,
    /// Deficit (`target_lanes - actual_lanes`) of the chosen bucket.
    pub deficit_lanes: f64,
    /// Target lanes for the chosen bucket (`x_i` if jog shares given, else `min(q_i, c_i)`).
    pub needs_lanes: f64,
    /// Whether `needs_lanes` is limited by the bucket's lane cap.
    pub at_cap: bool,
    /// Actual current burn in lanes on the chosen bucket.
    pub has_lanes: f64,
    /// Hours until the chosen bucket's target deadline (day-6 mark if open, else reset).
    pub until_hours: Option<f64>,
    /// Eligible non-empty buckets with `deficit <= 0` (already at or above target pace).
    pub full: Vec<String>,
    /// Eligible buckets with zero remaining allowance (`DONE`).
    pub empty: Vec<String>,
}

/// Choose which bucket should receive the next agent of `work_class`.
///
/// `actual_lanes` maps bucket name to its current burn in lanes (missing entries default to 0).
/// When `jog_shares` is provided, `x_i - g_i` is used as the deficit; otherwise
/// `min(q_i, c_i) - g_i` is used. Ties break to the earlier day-6 mark, then bucket name.
pub fn pick(
    buckets: &[Bucket],
    work_class: &str,
    actual_lanes: &HashMap<String, f64>,
    jog_shares: Option<&HashMap<String, f64>>,
) -> PickResult {
    let mut best: Option<(f64, f64, &Bucket, f64, bool, f64, f64)> = None;
    let mut full = Vec::new();
    let mut empty = Vec::new();

    for b in buckets {
        if !b.supports_work_class(work_class) {
            continue;
        }
        let dr = deadline_rate(b);
        if dr.is_done {
            empty.push(b.name.clone());
            continue;
        }
        let g_i = actual_lanes.get(&b.name).copied().unwrap_or(0.0).max(0.0);
        let target = if let Some(shares) = jog_shares {
            shares.get(&b.name).copied().unwrap_or(0.0)
        } else {
            match b.lane_cap {
                Some(c) => dr.lanes.min(c),
                None => dr.lanes,
            }
        };
        let at_cap = b
            .lane_cap
            .is_some_and(|c| (target - c).abs() <= 1e-6 || dr.lanes > c + EPS);
        let deficit = target - g_i;
        let until_h = if dr.hours_to_day6 > EPS {
            dr.hours_to_day6
        } else {
            dr.hours_to_reset
        };
        if deficit > EPS {
            let take = match best {
                None => true,
                Some((best_def, best_d6, best_b, _, _, _, _)) => {
                    if (deficit - best_def).abs() > 1e-9 {
                        deficit > best_def
                    } else if (dr.hours_to_day6 - best_d6).abs() > 1e-9 {
                        dr.hours_to_day6 < best_d6
                    } else {
                        b.name < best_b.name
                    }
                }
            };
            if take {
                best = Some((deficit, dr.hours_to_day6, b, target, at_cap, g_i, until_h));
            }
        } else {
            full.push(b.name.clone());
        }
    }

    match best {
        Some((deficit, _, b, target, at_cap, g_i, until_h)) => PickResult {
            work_class: work_class.to_string(),
            bucket: Some(b.name.clone()),
            deficit_lanes: deficit,
            needs_lanes: target,
            at_cap,
            has_lanes: g_i,
            until_hours: Some(until_h),
            full,
            empty,
        },
        None => PickResult {
            work_class: work_class.to_string(),
            bucket: None,
            deficit_lanes: 0.0,
            needs_lanes: 0.0,
            at_cap: false,
            has_lanes: 0.0,
            until_hours: None,
            full,
            empty,
        },
    }
}

/// One reset event on the cumulative supply step function across the planning horizon.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SupplyStep {
    /// Bucket whose weekly reset occurs at `hours_from_now`.
    pub bucket: String,
    /// Hours from `now` until this reset (`rho_k`).
    pub hours_from_now: f64,
    /// Total lane-hours usable strictly before this reset (`Sup(rho_k)`).
    pub supply_before_lane_hours: f64,
    /// Steady burn ceiling implied by this reset (`Sup(rho_k) / rho_k`).
    pub ceiling_lanes: f64,
    /// Refill added at this reset (`S_bucket`).
    pub refill_lane_hours: f64,
}

/// Build the cumulative supply step table across `[0, H]` where `H = max_i(R_i) + 168h`.
pub fn supply_steps(buckets: &[Bucket]) -> Vec<SupplyStep> {
    if buckets.is_empty() {
        return Vec::new();
    }
    let Some(max_r) = buckets
        .iter()
        .map(|b| b.hours_to_reset)
        .filter(|r| r.is_finite() && *r > EPS)
        .reduce(f64::max)
    else {
        return Vec::new();
    };
    let horizon = max_r + WEEK_HOURS;
    let initial_supply: f64 = buckets.iter().map(Bucket::remaining_lane_hours).sum();

    let mut events: Vec<(f64, String, f64)> = Vec::new();
    for b in buckets {
        if !b.hours_to_reset.is_finite() || b.hours_to_reset <= EPS {
            continue;
        }
        let size = b.size_lane_hours();
        let mut t = b.hours_to_reset;
        while t <= horizon + EPS {
            events.push((t, b.name.clone(), size));
            t += WEEK_HOURS;
        }
    }
    events.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    // Work usable strictly before rho_k sums all refills strictly earlier than rho_k.
    let mut out = Vec::with_capacity(events.len());
    let mut cum_before = initial_supply;
    let mut i = 0;
    while i < events.len() {
        let t = events[i].0;
        let mut j = i;
        while j < events.len() && (events[j].0 - t).abs() <= EPS {
            j += 1;
        }
        let mut batch_refill = 0.0;
        for (ev_t, name, size) in &events[i..j] {
            out.push(SupplyStep {
                bucket: name.clone(),
                hours_from_now: *ev_t,
                supply_before_lane_hours: cum_before,
                ceiling_lanes: cum_before / *ev_t,
                refill_lane_hours: *size,
            });
            batch_refill += *size;
        }
        cum_before += batch_refill;
        i = j;
    }
    out
}

/// Gap-risk analysis returned by [`gap_ceiling`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GapAnalysis {
    /// Effective sustained no-gap ceiling (`min(closed_form_ceiling, simulated_ceiling)`).
    pub ceiling_lanes: f64,
    /// Closed-form ceiling `G* = min_k Sup(rho_k) / rho_k`.
    pub closed_form_ceiling_lanes: f64,
    /// Earliest-reset-first cap-aware simulated ceiling (`<= closed_form_ceiling_lanes`).
    pub simulated_ceiling_lanes: f64,
    /// Bucket name at the binding reset for `ceiling_lanes`.
    pub binding_bucket: Option<String>,
    /// Hours from `now` to the binding reset.
    pub binding_hours: Option<f64>,
    /// Next-reset gap rate `G_1 = (sum_i A_i) / rho_1`.
    pub next_reset_gap_rate: f64,
    /// Bucket of the next reset.
    pub next_reset_bucket: Option<String>,
    /// Hours from `now` until the next reset (`rho_1`).
    pub next_reset_hours: Option<f64>,
    /// `actual_total_lanes / ceiling_lanes` (`0.0` if `ceiling_lanes == 0` and burn is 0).
    pub ratio: f64,
    /// `actual_total_lanes / next_reset_gap_rate`.
    pub next_reset_ratio: f64,
    /// Expected hours of darkness before the binding reset if `actual_total_lanes > ceiling_lanes`.
    pub dark_hours: f64,
    /// Hours from `now` when darkness begins (`None` when `dark_hours == 0`).
    pub dark_start_hours: Option<f64>,
    /// Hours from `now` when darkness ends at the binding reset (`None` when `dark_hours == 0`).
    pub dark_end_hours: Option<f64>,
    /// Long-run sustainable supply rate `P = sum_i S_i / 168h`.
    pub supply_rate_lanes: f64,
    /// Full supply step table across the horizon.
    pub steps: Vec<SupplyStep>,
}

/// Simulate steady total burn `rate` over `[0, horizon]` by draining soonest-resetting buckets
/// first while respecting each bucket's lane cap.
///
/// Tracks two failure modes:
/// 1. True darkness: every bucket is empty (`total_rate == 0`) before `horizon`.
/// 2. Expiry shortfall: unburned allowance expires at resets so effective cumulative supply
///    strictly before a reset `rho_k` drops below `rate * rho_k`.
///
/// Returns `None` if `rate` survives `[0, horizon]`, or
/// `Some((dark_start_hours, binding_reset_hours, binding_bucket, dark_hours))` for the first
/// failing reset.
fn simulate_steady_burn(
    buckets: &[Bucket],
    steps: &[SupplyStep],
    horizon: f64,
    rate: f64,
) -> Option<(f64, f64, String, f64)> {
    if rate <= EPS {
        return None;
    }
    struct SimBucket {
        name: String,
        rem: f64,
        next_reset: f64,
        size: f64,
        cap: f64,
    }
    let mut state: Vec<SimBucket> = buckets
        .iter()
        .filter(|b| b.hours_to_reset.is_finite() && b.hours_to_reset > EPS)
        .map(|b| SimBucket {
            name: b.name.clone(),
            rem: b.remaining_lane_hours(),
            next_reset: b.hours_to_reset,
            size: b.size_lane_hours(),
            cap: b.lane_cap.unwrap_or(f64::INFINITY),
        })
        .collect();
    if state.is_empty() {
        return Some((0.0, horizon, String::new(), horizon));
    }

    let mut t = 0.0;
    let mut cum_expired = 0.0;
    let mut guard = 0usize;
    while t < horizon - 1e-7 {
        guard += 1;
        if guard > 10_000 {
            break;
        }
        let mut next_reset_t = horizon;
        let mut next_reset_name = String::new();
        for s in &state {
            if s.next_reset < next_reset_t - EPS
                || ((s.next_reset - next_reset_t).abs() <= EPS
                    && (next_reset_name.is_empty() || s.name < next_reset_name))
            {
                next_reset_t = s.next_reset;
                next_reset_name = s.name.clone();
            }
        }
        // Order live buckets by soonest reset first.
        let mut order: Vec<usize> = (0..state.len())
            .filter(|&i| state[i].rem > 1e-11 && state[i].cap > EPS)
            .collect();
        order.sort_by(|&a, &b| {
            state[a]
                .next_reset
                .total_cmp(&state[b].next_reset)
                .then_with(|| state[a].name.cmp(&state[b].name))
        });

        let mut remaining_rate = rate;
        let mut alloc: Vec<(usize, f64)> = Vec::new();
        for idx in order {
            if remaining_rate <= 1e-11 {
                break;
            }
            let take = remaining_rate.min(state[idx].cap);
            if take > 1e-11 {
                alloc.push((idx, take));
                remaining_rate -= take;
            }
        }
        if alloc.is_empty() {
            // Every bucket is empty: true gap (darkness) until `next_reset_t`.
            return Some((
                t,
                next_reset_t,
                next_reset_name,
                (next_reset_t - t).max(0.0),
            ));
        }

        let mut dt = next_reset_t - t;
        for &(idx, r) in &alloc {
            let empty_in = state[idx].rem / r;
            if empty_in < dt {
                dt = empty_in;
            }
        }
        if dt <= 1e-12 {
            t = next_reset_t;
        } else {
            for &(idx, r) in &alloc {
                state[idx].rem = (state[idx].rem - r * dt).max(0.0);
            }
            t += dt;
        }

        if (t - next_reset_t).abs() <= 1e-7 {
            t = next_reset_t;
            // Check effective supply strictly before this reset (accounting for earlier expiry).
            if let Some(step) = steps
                .iter()
                .find(|st| (st.hours_from_now - next_reset_t).abs() <= 1e-6)
            {
                let eff_supply = (step.supply_before_lane_hours - cum_expired).max(0.0);
                if rate * next_reset_t > eff_supply + 1e-5 {
                    let dark = (next_reset_t - eff_supply / rate).max(0.0);
                    return Some((
                        (next_reset_t - dark).max(0.0),
                        next_reset_t,
                        step.bucket.clone(),
                        dark,
                    ));
                }
            }
            if t < horizon - 1e-7 {
                for s in &mut state {
                    if (s.next_reset - next_reset_t).abs() <= 1e-7 {
                        cum_expired += s.rem;
                        s.rem = s.size;
                        s.next_reset += WEEK_HOURS;
                    }
                }
            }
        }
    }
    None
}

/// Compute closed-form and simulated no-gap ceilings, next-reset gap rate, and dark interval.
pub fn gap_ceiling(buckets: &[Bucket], actual_total_lanes: f64) -> GapAnalysis {
    let steps = supply_steps(buckets);
    let supply_rate_lanes: f64 = buckets
        .iter()
        .map(|b| b.size_lane_hours() / WEEK_HOURS)
        .sum();
    if steps.is_empty() {
        return GapAnalysis {
            ceiling_lanes: 0.0,
            closed_form_ceiling_lanes: 0.0,
            simulated_ceiling_lanes: 0.0,
            binding_bucket: None,
            binding_hours: None,
            next_reset_gap_rate: 0.0,
            next_reset_bucket: None,
            next_reset_hours: None,
            ratio: 0.0,
            next_reset_ratio: 0.0,
            dark_hours: 0.0,
            dark_start_hours: None,
            dark_end_hours: None,
            supply_rate_lanes,
            steps,
        };
    }

    let first = &steps[0];
    let next_reset_gap_rate = first.ceiling_lanes;
    let next_reset_bucket = Some(first.bucket.clone());
    let next_reset_hours = Some(first.hours_from_now);

    let mut min_step = &steps[0];
    for s in &steps[1..] {
        if s.ceiling_lanes < min_step.ceiling_lanes - 1e-12 {
            min_step = s;
        }
    }
    let closed_form = min_step.ceiling_lanes;
    let horizon = steps.last().map(|s| s.hours_from_now).unwrap_or(0.0);

    // Binary search for the highest rate that passes the cap-aware earliest-reset-first check.
    let simulated = if simulate_steady_burn(buckets, &steps, horizon, closed_form).is_none() {
        closed_form
    } else {
        let mut lo = 0.0;
        let mut hi = closed_form;
        for _ in 0..64 {
            let mid = 0.5 * (lo + hi);
            if simulate_steady_burn(buckets, &steps, horizon, mid).is_none() {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo.min(closed_form)
    };

    let ceiling = closed_form.min(simulated);

    // Determine binding reset and dark interval at actual_total_lanes.
    let (mut binding_bucket, mut binding_hours, mut dark_hours, mut dark_start, mut dark_end) = (
        Some(min_step.bucket.clone()),
        Some(min_step.hours_from_now),
        0.0,
        None,
        None,
    );

    if actual_total_lanes > ceiling + EPS {
        // Check closed-form earliest binding reset where Sup(rho_k) < g_now * rho_k.
        let closed_dark = steps
            .iter()
            .filter(|s| actual_total_lanes * s.hours_from_now > s.supply_before_lane_hours + EPS)
            .min_by(|a, b| a.hours_from_now.total_cmp(&b.hours_from_now));

        if let Some((gap_start, gap_end, sim_bucket, sim_dark)) =
            simulate_steady_burn(buckets, &steps, horizon, actual_total_lanes)
        {
            if let Some(cs) = closed_dark {
                let cs_dark =
                    (cs.hours_from_now - cs.supply_before_lane_hours / actual_total_lanes).max(0.0);
                // Prefer the earlier gap event (when expiry makes a reset fail earlier than closed form).
                if gap_end < cs.hours_from_now - 1e-6 || sim_dark > cs_dark + 1e-6 {
                    binding_bucket = Some(sim_bucket);
                    binding_hours = Some(gap_end);
                    dark_hours = sim_dark;
                    dark_start = Some(gap_start);
                    dark_end = Some(gap_end);
                } else {
                    binding_bucket = Some(cs.bucket.clone());
                    binding_hours = Some(cs.hours_from_now);
                    dark_hours = cs_dark;
                    dark_start = Some((cs.hours_from_now - cs_dark).max(0.0));
                    dark_end = Some(cs.hours_from_now);
                }
            } else {
                binding_bucket = Some(sim_bucket);
                binding_hours = Some(gap_end);
                dark_hours = sim_dark;
                dark_start = Some(gap_start);
                dark_end = Some(gap_end);
            }
        } else if let Some(cs) = closed_dark {
            let cs_dark =
                (cs.hours_from_now - cs.supply_before_lane_hours / actual_total_lanes).max(0.0);
            binding_bucket = Some(cs.bucket.clone());
            binding_hours = Some(cs.hours_from_now);
            dark_hours = cs_dark;
            dark_start = Some((cs.hours_from_now - cs_dark).max(0.0));
            dark_end = Some(cs.hours_from_now);
        }
    } else if simulated < closed_form - 1e-6 {
        // When caps/expiry strictly tighten the ceiling, report the reset where simulated ceiling binds.
        if let Some((_, gap_end, sim_bucket, _)) = simulate_steady_burn(
            buckets,
            &steps,
            horizon,
            (simulated + 1e-4).min(closed_form),
        ) {
            binding_bucket = Some(sim_bucket);
            binding_hours = Some(gap_end);
        }
    }

    let ratio = if ceiling > EPS {
        actual_total_lanes / ceiling
    } else if actual_total_lanes > EPS {
        f64::INFINITY
    } else {
        0.0
    };
    let next_reset_ratio = if next_reset_gap_rate > EPS {
        actual_total_lanes / next_reset_gap_rate
    } else if actual_total_lanes > EPS {
        f64::INFINITY
    } else {
        0.0
    };

    GapAnalysis {
        ceiling_lanes: ceiling,
        closed_form_ceiling_lanes: closed_form,
        simulated_ceiling_lanes: simulated,
        binding_bucket,
        binding_hours,
        next_reset_gap_rate,
        next_reset_bucket,
        next_reset_hours,
        ratio,
        next_reset_ratio,
        dark_hours,
        dark_start_hours: dark_start,
        dark_end_hours: dark_end,
        supply_rate_lanes,
        steps,
    }
}

/// Finish floor returned by [`finish_floor`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FinishFloor {
    /// Minimum steady total burn (lanes) to finish all non-late buckets by their day-6 marks
    /// (and late buckets' reachable work by their resets).
    pub floor_lanes: f64,
    /// Bucket whose deadline determines `floor_lanes`.
    pub binding_bucket: Option<String>,
    /// Hours from `now` to that binding deadline.
    pub binding_hours: Option<f64>,
    /// Buckets that are already `LATE` and therefore reported separately from the day-6 floor.
    pub late_buckets: Vec<String>,
}

/// Compute the finish floor `F`: the least steady total burn that finishes every bucket on time.
///
/// Buckets that are `LATE` (past day 6 or exceeding their cap before day 6) are listed in
/// `late_buckets`; their reachable work before reset is accounted for at their reset deadline so
/// their impossible day-6 spike does not mask the fleet's sustainable floor.
pub fn finish_floor(buckets: &[Bucket]) -> FinishFloor {
    let mut entries: Vec<(f64, f64, String)> = Vec::new();
    let mut late_buckets = Vec::new();

    for b in buckets {
        let dr = deadline_rate(b);
        if dr.is_done {
            continue;
        }
        if dr.is_late {
            late_buckets.push(b.name.clone());
            let reachable_total = dr.reachable_day6_lane_hours + dr.day7_spill_lane_hours;
            if dr.hours_to_reset > EPS && reachable_total > EPS {
                entries.push((dr.hours_to_reset, reachable_total, b.name.clone()));
            }
        } else if dr.hours_to_day6 > EPS {
            entries.push((dr.hours_to_day6, dr.remaining_lane_hours, b.name.clone()));
        }
    }

    entries.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

    let mut floor = 0.0;
    let mut binding_bucket = None;
    let mut binding_hours = None;
    let mut cum_work = 0.0;
    let mut i = 0;
    while i < entries.len() {
        let d = entries[i].0;
        let mut j = i;
        while j < entries.len() && (entries[j].0 - d).abs() <= EPS {
            cum_work += entries[j].1;
            j += 1;
        }
        let rate = cum_work / d;
        if rate > floor + 1e-12 {
            floor = rate;
            binding_bucket = Some(entries[j - 1].2.clone());
            binding_hours = Some(d);
        }
        i = j;
    }

    FinishFloor {
        floor_lanes: floor,
        binding_bucket,
        binding_hours,
        late_buckets,
    }
}

/// Generate the planning-horizon jobs for `buckets`, returning `(jobs, horizon_hours)`.
///
/// The horizon is `max_i(R_i) + 168h`. Current-cycle buckets that cannot finish by their day-6
/// mark under their cap are split into an on-time job due at `D_i` and a day-7 job due at `R_i`.
/// Future cycles whose day-6 mark lies past `H` are truncated at `H` with work scaled linearly by
/// the fraction of their active window (`168 - margin`) that falls inside `[r, H]`.
pub fn jobs_for(buckets: &[Bucket]) -> (Vec<Job>, f64) {
    let Some(max_r) = buckets
        .iter()
        .map(|b| b.hours_to_reset)
        .filter(|r| r.is_finite() && *r > EPS)
        .reduce(f64::max)
    else {
        return (Vec::new(), 0.0);
    };
    let horizon = max_r + WEEK_HOURS;
    let mut jobs = Vec::new();

    for b in buckets {
        if !b.hours_to_reset.is_finite() || b.hours_to_reset <= EPS || b.lane_rate <= EPS {
            continue;
        }
        let size = b.size_lane_hours();
        let rem = b.remaining_lane_hours();
        let r0 = b.hours_to_reset;
        let d0 = r0 - b.margin_hours;
        let cap = b.lane_cap;

        if rem > EPS {
            let mut ontime = if d0 > EPS { rem } else { 0.0 };
            if let Some(c) = cap {
                ontime = ontime.min(c * d0.max(0.0));
            }
            if ontime > EPS {
                jobs.push(Job {
                    bucket: b.name.clone(),
                    cycle: 0,
                    is_day7: false,
                    release: 0.0,
                    deadline: d0,
                    work: ontime,
                    cap,
                });
            }
            let late = rem - ontime;
            if late > EPS {
                let start = d0.max(0.0);
                let span = (r0 - start).max(0.0);
                let work = match cap {
                    Some(c) => late.min(c * span),
                    None => late,
                };
                if work > EPS && span > EPS {
                    jobs.push(Job {
                        bucket: b.name.clone(),
                        cycle: 0,
                        is_day7: true,
                        release: start,
                        deadline: r0,
                        work,
                        cap,
                    });
                }
            }
        }

        let active_span = (WEEK_HOURS - b.margin_hours).max(EPS);
        let mut k = 1u32;
        let mut r = r0;
        while r < horizon - EPS {
            let dd = r + active_span;
            let end = dd.min(horizon);
            let span = end - r;
            if span > EPS {
                let mut w = if dd <= horizon + EPS {
                    size
                } else {
                    size * span / active_span
                };
                if let Some(c) = cap {
                    w = w.min(c * span);
                }
                if w > EPS {
                    jobs.push(Job {
                        bucket: b.name.clone(),
                        cycle: k,
                        is_day7: false,
                        release: r,
                        deadline: end,
                        work: w,
                        cap,
                    });
                }
            }
            k += 1;
            r += WEEK_HOURS;
        }
    }

    (jobs, horizon)
}

/// One constant-rate piece of the ideal jog step function.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JogStep {
    /// Start of the interval in hours from `now`.
    pub start: f64,
    /// End of the interval in hours from `now`.
    pub end: f64,
    /// Total fleet burn rate in lanes during `[start, end]`.
    pub lanes: f64,
}

/// Explicit per-job allocation on one elementary interval `[start, end]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JobAllocation {
    /// Index into the `jobs` slice passed to [`jog_profile`].
    pub job_index: usize,
    /// Elementary interval start (hours from `now`).
    pub start: f64,
    /// Elementary interval end (hours from `now`).
    pub end: f64,
    /// Work performed by this job on `[start, end]` in lane-hours.
    pub work: f64,
}

/// Result of [`jog_profile`]: the merged step function and an explicit feasible schedule.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JogProfile {
    /// Merged piecewise-constant total rate `g*(t)` across the horizon.
    pub steps: Vec<JogStep>,
    /// Elementary interval boundaries `[t_0, t_1, ..., t_m]`.
    pub cuts: Vec<f64>,
    /// Optimal total rate on each elementary interval `[cuts[e], cuts[e+1]]`.
    pub interval_rates: Vec<f64>,
    /// Explicit per-job allocations on elementary intervals achieving `interval_rates`.
    pub allocations: Vec<JobAllocation>,
}

impl JogProfile {
    /// Ideal total fleet burn rate at `t = 0` (now), in lanes.
    pub fn target_now(&self) -> f64 {
        self.steps
            .first()
            .filter(|s| s.start <= 1e-6)
            .map(|s| s.lanes)
            .unwrap_or(0.0)
    }

    /// Next step change after `t = 0`, if any: `(hours_from_now, new_lanes)`.
    pub fn next_step(&self) -> Option<(f64, f64)> {
        if self.steps.len() >= 2 {
            Some((self.steps[1].start, self.steps[1].lanes))
        } else {
            None
        }
    }
}

/// Merge adjacent [`JogStep`] entries with identical rate (within `1e-5` lanes).
fn merge_steps(mut steps: Vec<JogStep>) -> Vec<JogStep> {
    steps.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut merged: Vec<JogStep> = Vec::new();
    for s in steps {
        if s.end - s.start <= 1e-9 {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if (last.end - s.start).abs() <= 1e-6 && (last.lanes - s.lanes).abs() <= 1e-4 {
                last.end = s.end;
                continue;
            }
        }
        merged.push(s);
    }
    merged
}

/// Uncapped ideal jog profile via Yao-Demers-Shenker (1995): repeatedly select the densest
/// `[a, b]` interval and fix its rate. Used directly when uncapped and as a cross-check for
/// [`jog_profile`].
pub fn jog_profile_uncapped(jobs: &[Job]) -> Vec<JogStep> {
    let mut live: Vec<&Job> = jobs
        .iter()
        .filter(|j| j.work > EPS && j.deadline > j.release + EPS)
        .collect();
    let mut removed: Vec<(f64, f64)> = Vec::new();
    let mut out: Vec<JogStep> = Vec::new();

    let avail = |a: f64, b: f64, rem: &[(f64, f64)]| -> f64 {
        let covered: f64 = rem
            .iter()
            .map(|&(x, y)| (b.min(y) - a.max(x)).max(0.0))
            .sum();
        (b - a - covered).max(0.0)
    };

    while !live.is_empty() {
        let mut releases: Vec<f64> = live.iter().map(|j| j.release).collect();
        releases.sort_by(f64::total_cmp);
        releases.dedup_by(|a, b| (*a - *b).abs() <= EPS);

        let mut deadlines: Vec<f64> = live.iter().map(|j| j.deadline).collect();
        deadlines.sort_by(f64::total_cmp);
        deadlines.dedup_by(|a, b| (*a - *b).abs() <= EPS);

        let mut best: Option<(f64, f64, f64)> = None;
        for &a in &releases {
            for &b in &deadlines {
                if b <= a + EPS {
                    continue;
                }
                let len = avail(a, b, &removed);
                if len <= EPS {
                    continue;
                }
                let w: f64 = live
                    .iter()
                    .filter(|j| j.release >= a - EPS && j.deadline <= b + EPS)
                    .map(|j| j.work)
                    .sum();
                if w > EPS {
                    let density = w / len;
                    if best.is_none_or(|(best_d, _, _)| density > best_d + 1e-12) {
                        best = Some((density, a, b));
                    }
                }
            }
        }
        let Some((rate, a, b)) = best else {
            break;
        };

        let mut cuts = vec![a, b];
        for &(x, y) in &removed {
            if x > a + EPS && x < b - EPS {
                cuts.push(x);
            }
            if y > a + EPS && y < b - EPS {
                cuts.push(y);
            }
        }
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|x, y| (*x - *y).abs() <= EPS);

        for pair in cuts.windows(2) {
            let (x, y) = (pair[0], pair[1]);
            if y - x <= EPS {
                continue;
            }
            let covered = removed.iter().any(|&(p, q)| p <= x + EPS && q >= y - EPS);
            if !covered {
                out.push(JogStep {
                    start: x,
                    end: y,
                    lanes: rate,
                });
            }
        }

        live.retain(|j| !(j.release >= a - EPS && j.deadline <= b + EPS));
        // Merge [a, b] into `removed` keeping intervals disjoint.
        removed.push((a, b));
        removed.sort_by(|p, q| p.0.total_cmp(&q.0));
        let mut coalesced: Vec<(f64, f64)> = Vec::new();
        for (x, y) in removed {
            if let Some(last) = coalesced.last_mut() {
                if x <= last.1 + EPS {
                    last.1 = last.1.max(y);
                    continue;
                }
            }
            coalesced.push((x, y));
        }
        removed = coalesced;
    }

    merge_steps(out)
}

/// Dinic maximum-flow solver for small floating-point transport networks (~30 nodes).
struct Dinic {
    adj: Vec<Vec<Edge>>,
    level: Vec<i32>,
    ptr: Vec<usize>,
}

#[derive(Clone, Copy)]
struct Edge {
    to: usize,
    rev: usize,
    cap: f64,
    flow: f64,
}

impl Dinic {
    fn new(n: usize) -> Self {
        Self {
            adj: vec![Vec::new(); n],
            level: vec![-1; n],
            ptr: vec![0; n],
        }
    }

    fn add_edge(&mut self, from: usize, to: usize, cap: f64) -> (usize, usize) {
        let a_idx = self.adj[from].len();
        let b_idx = self.adj[to].len();
        self.adj[from].push(Edge {
            to,
            rev: b_idx,
            cap,
            flow: 0.0,
        });
        self.adj[to].push(Edge {
            to: from,
            rev: a_idx,
            cap: 0.0,
            flow: 0.0,
        });
        (from, a_idx)
    }

    fn bfs(&mut self, s: usize, t: usize) -> bool {
        self.level.fill(-1);
        self.level[s] = 0;
        let mut q = VecDeque::new();
        q.push_back(s);
        while let Some(v) = q.pop_front() {
            for e in &self.adj[v] {
                if e.cap - e.flow > 1e-12 && self.level[e.to] < 0 {
                    self.level[e.to] = self.level[v] + 1;
                    q.push_back(e.to);
                }
            }
        }
        self.level[t] >= 0
    }

    fn dfs(&mut self, v: usize, t: usize, pushed: f64) -> f64 {
        if pushed <= 1e-12 || v == t {
            return pushed;
        }
        while self.ptr[v] < self.adj[v].len() {
            let idx = self.ptr[v];
            let (to, rev, rem) = {
                let e = self.adj[v][idx];
                (e.to, e.rev, e.cap - e.flow)
            };
            if rem > 1e-12 && self.level[to] == self.level[v] + 1 {
                let tr = self.dfs(to, t, pushed.min(rem));
                if tr > 1e-12 {
                    self.adj[v][idx].flow += tr;
                    self.adj[to][rev].flow -= tr;
                    return tr;
                }
            }
            self.ptr[v] += 1;
        }
        0.0
    }

    fn max_flow(&mut self, s: usize, t: usize) -> f64 {
        let mut total = 0.0;
        while self.bfs(s, t) {
            self.ptr.fill(0);
            loop {
                let pushed = self.dfs(s, t, f64::INFINITY);
                if pushed <= 1e-12 {
                    break;
                }
                total += pushed;
            }
        }
        total
    }

    /// Nodes reachable from `s` in the residual graph (defines the minimal s-t min-cut).
    fn reachable_from(&self, s: usize, tol: f64) -> Vec<bool> {
        let mut vis = vec![false; self.adj.len()];
        let mut q = VecDeque::new();
        vis[s] = true;
        q.push_back(s);
        while let Some(v) = q.pop_front() {
            for e in &self.adj[v] {
                if !vis[e.to] && e.cap - e.flow > tol {
                    vis[e.to] = true;
                    q.push_back(e.to);
                }
            }
        }
        vis
    }
}

/// Capped lexicographically optimal jog profile (flow form; Fujishige 1980 / Megiddo 1974).
///
/// Minimises peak rate, maximises trough rate, and minimises variance simultaneously among all
/// feasible schedules respecting every job's `[release, deadline]` window and optional lane cap.
/// When all jobs are uncapped, produces the same step function as [`jog_profile_uncapped`].
pub fn jog_profile(jobs: &[Job]) -> JogProfile {
    let valid_jobs: Vec<usize> = (0..jobs.len())
        .filter(|&i| jobs[i].work > EPS && jobs[i].deadline > jobs[i].release + EPS)
        .collect();
    if valid_jobs.is_empty() {
        return JogProfile {
            steps: Vec::new(),
            cuts: Vec::new(),
            interval_rates: Vec::new(),
            allocations: Vec::new(),
        };
    }

    let mut cuts: Vec<f64> = Vec::with_capacity(valid_jobs.len() * 2);
    for &ji in &valid_jobs {
        cuts.push(jobs[ji].release);
        cuts.push(jobs[ji].deadline);
    }
    cuts.sort_by(f64::total_cmp);
    cuts.dedup_by(|a, b| (*a - *b).abs() <= EPS);
    if cuts.len() < 2 {
        return JogProfile {
            steps: Vec::new(),
            cuts,
            interval_rates: Vec::new(),
            allocations: Vec::new(),
        };
    }

    let m = cuts.len() - 1;
    let lens: Vec<f64> = (0..m).map(|e| cuts[e + 1] - cuts[e]).collect();

    // For each job, record which elementary intervals lie inside its [release, deadline].
    let job_intervals: Vec<Vec<usize>> = (0..jobs.len())
        .map(|ji| {
            let j = &jobs[ji];
            (0..m)
                .filter(|&e| cuts[e] >= j.release - EPS && cuts[e + 1] <= j.deadline + EPS)
                .collect()
        })
        .collect();

    let mut active_jobs: Vec<usize> = valid_jobs;
    let mut active_ivs: Vec<usize> = (0..m).collect();
    let mut base_rate = vec![0.0_f64; m];
    let mut final_rate = vec![0.0_f64; m];
    let mut alloc_map: HashMap<(usize, usize), f64> = HashMap::new();

    struct FlowSolution {
        dinic: Dinic,
        flow: f64,
        total_w: f64,
        je_edges: Vec<(usize, usize, usize, usize)>,
    }

    // Build and run max-flow on the current active subproblem at candidate ceiling `level`.
    let run_flow = |a_jobs: &[usize],
                    a_ivs: &[usize],
                    base: &[f64],
                    rem_work: &HashMap<usize, f64>,
                    level: f64|
     -> FlowSolution {
        let nj = a_jobs.len();
        let ne = a_ivs.len();
        let s = 0usize;
        let t = 1 + nj + ne;
        let mut dinic = Dinic::new(t + 1);
        let mut iv_pos: HashMap<usize, usize> = HashMap::with_capacity(ne);
        for (pos, &e) in a_ivs.iter().enumerate() {
            iv_pos.insert(e, pos);
        }

        let mut total_w = 0.0;
        let mut je_edges = Vec::new();
        for (jp, &ji) in a_jobs.iter().enumerate() {
            let w = rem_work.get(&ji).copied().unwrap_or(jobs[ji].work);
            total_w += w;
            dinic.add_edge(s, 1 + jp, w);
            for &e in &job_intervals[ji] {
                if let Some(&ep) = iv_pos.get(&e) {
                    let cap = match jobs[ji].cap {
                        Some(c) => c * lens[e],
                        None => 1e15,
                    };
                    let (u, edge_idx) = dinic.add_edge(1 + jp, 1 + nj + ep, cap);
                    je_edges.push((ji, e, u, edge_idx));
                }
            }
        }
        for (ep, &e) in a_ivs.iter().enumerate() {
            let avail = (level - base[e]).max(0.0) * lens[e];
            dinic.add_edge(1 + nj + ep, t, avail);
        }
        let flow = dinic.max_flow(s, t);
        FlowSolution {
            dinic,
            flow,
            total_w,
            je_edges,
        }
    };

    let mut rem_work: HashMap<usize, f64> =
        active_jobs.iter().map(|&ji| (ji, jobs[ji].work)).collect();

    let mut round = 0usize;
    while !active_jobs.is_empty() && !active_ivs.is_empty() {
        round += 1;
        if round > m + jobs.len() + 5 {
            break;
        }
        let total_w: f64 = active_jobs.iter().map(|ji| rem_work[ji]).sum();
        if total_w <= EPS {
            break;
        }

        // Find a feasible upper bound `hi`.
        let max_base = active_ivs
            .iter()
            .map(|&e| base_rate[e])
            .fold(0.0_f64, f64::max);
        let min_len = active_ivs
            .iter()
            .map(|&e| lens[e])
            .fold(f64::INFINITY, f64::min)
            .max(EPS);
        let mut hi = (max_base + total_w / min_len).max(1.0);
        // Verify feasibility at hi (in case of tight caps on some jobs, clamp if needed).
        let max_possible = run_flow(&active_jobs, &active_ivs, &base_rate, &rem_work, hi).flow;
        if max_possible < total_w - 1e-6 {
            // Try doubling once in case hi wasn't high enough.
            hi *= 16.0;
        }

        // Bisect for the minimum feasible ceiling L_k.
        let mut lo = 0.0;
        let mut hi_b = hi;
        for _ in 0..70 {
            let mid = 0.5 * (lo + hi_b);
            let sol = run_flow(&active_jobs, &active_ivs, &base_rate, &rem_work, mid);
            if sol.flow >= sol.total_w - 1e-9 * sol.total_w.max(1.0) {
                hi_b = mid;
            } else {
                lo = mid;
            }
        }
        let l_approx = hi_b;

        // Probe slightly below l_approx to extract the tight minimal s-t min-cut (J_S, E_S).
        let mut probe_delta = (l_approx * 1e-6).max(1e-7);
        let mut cut_jobs: Vec<usize> = Vec::new();
        let mut cut_ivs: Vec<usize> = Vec::new();
        for _ in 0..10 {
            let l_probe = (l_approx - probe_delta).max(0.0);
            let sol = run_flow(&active_jobs, &active_ivs, &base_rate, &rem_work, l_probe);
            if sol.flow < sol.total_w - 1e-10 {
                let vis = sol.dinic.reachable_from(0, 1e-10);
                let nj = active_jobs.len();
                cut_jobs = active_jobs
                    .iter()
                    .enumerate()
                    .filter(|(jp, _)| vis[1 + jp])
                    .map(|(_, &ji)| ji)
                    .collect();
                cut_ivs = active_ivs
                    .iter()
                    .enumerate()
                    .filter(|(ep, _)| vis[1 + nj + ep])
                    .map(|(_, &e)| e)
                    .collect();
                if !cut_jobs.is_empty() && !cut_ivs.is_empty() {
                    break;
                }
            }
            probe_delta *= 4.0;
        }

        if cut_jobs.is_empty() || cut_ivs.is_empty() {
            // All remaining active jobs/intervals are tight together at l_approx.
            let sol = run_flow(
                &active_jobs,
                &active_ivs,
                &base_rate,
                &rem_work,
                l_approx + 1e-8,
            );
            for (ji, e, u, idx) in sol.je_edges {
                let f = sol.dinic.adj[u][idx].flow;
                if f > 1e-11 {
                    *alloc_map.entry((ji, e)).or_insert(0.0) += f;
                }
            }
            for &e in &active_ivs {
                final_rate[e] = base_rate[e].max(l_approx);
            }
            active_jobs.clear();
            active_ivs.clear();
            break;
        }

        let in_cut_ivs: Vec<bool> = {
            let mut v = vec![false; m];
            for &e in &cut_ivs {
                v[e] = true;
            }
            v
        };
        let in_active_ivs: Vec<bool> = {
            let mut v = vec![false; m];
            for &e in &active_ivs {
                v[e] = true;
            }
            v
        };

        // Compute exact L_k from the cut via water-filling on `cut_ivs`.
        // Every job j in cut_jobs must saturate its edges to active intervals outside cut_ivs.
        let mut forced_out_per_job: HashMap<usize, f64> = HashMap::new();
        let mut total_rem_in_cut = 0.0;
        for &ji in &cut_jobs {
            let mut forced = 0.0;
            for &e in &job_intervals[ji] {
                if in_active_ivs[e] && !in_cut_ivs[e] {
                    if let Some(c) = jobs[ji].cap {
                        forced += c * lens[e];
                    }
                }
            }
            let w_left = (rem_work[&ji] - forced).max(0.0);
            forced_out_per_job.insert(ji, forced);
            total_rem_in_cut += w_left;
        }

        // Exact water-filling level on `cut_ivs` with floors `base_rate[e]`:
        // sum_{e in cut_ivs} max(0, L - base_rate[e]) * lens[e] = total_rem_in_cut.
        let mut sorted_cut_ivs = cut_ivs.clone();
        sorted_cut_ivs.sort_by(|&a, &b| base_rate[a].total_cmp(&base_rate[b]));
        let mut l_exact = l_approx;
        let mut acc_len = 0.0;
        let mut acc_base_len = 0.0;
        for (idx, &e) in sorted_cut_ivs.iter().enumerate() {
            acc_len += lens[e];
            acc_base_len += base_rate[e] * lens[e];
            let cand = (total_rem_in_cut + acc_base_len) / acc_len;
            let next_base = sorted_cut_ivs
                .get(idx + 1)
                .map(|&ne| base_rate[ne])
                .unwrap_or(f64::INFINITY);
            if cand <= next_base + 1e-11 {
                l_exact = cand;
                break;
            }
        }

        // Commit forced cap-saturated allocations from cut_jobs -> (active_ivs \ cut_ivs).
        for &ji in &cut_jobs {
            if let Some(c) = jobs[ji].cap {
                for &e in &job_intervals[ji] {
                    if in_active_ivs[e] && !in_cut_ivs[e] {
                        let amt = c * lens[e];
                        *alloc_map.entry((ji, e)).or_insert(0.0) += amt;
                        base_rate[e] += c;
                    }
                }
            }
            let w_left = (rem_work[&ji] - forced_out_per_job[&ji]).max(0.0);
            rem_work.insert(ji, w_left);
        }

        // Solve exact flow inside (cut_jobs, cut_ivs) at l_exact to record clean allocations.
        let sub_sol = run_flow(&cut_jobs, &cut_ivs, &base_rate, &rem_work, l_exact + 1e-9);
        for (ji, e, u, idx) in sub_sol.je_edges {
            let f = sub_sol.dinic.adj[u][idx].flow;
            if f > 1e-11 {
                *alloc_map.entry((ji, e)).or_insert(0.0) += f;
            }
        }

        // Fix rates for all intervals in cut_ivs.
        for &e in &cut_ivs {
            final_rate[e] = base_rate[e].max(l_exact);
        }

        let in_cut_jobs: HashMap<usize, bool> = cut_jobs.iter().map(|&ji| (ji, true)).collect();
        active_jobs.retain(|ji| !in_cut_jobs.contains_key(ji));
        active_ivs.retain(|&e| !in_cut_ivs[e]);
    }

    // Any remaining active intervals carry only their accumulated base_rate.
    for &e in &active_ivs {
        final_rate[e] = base_rate[e];
    }

    let raw_steps: Vec<JogStep> = (0..m)
        .map(|e| JogStep {
            start: cuts[e],
            end: cuts[e + 1],
            lanes: final_rate[e],
        })
        .collect();
    let steps = merge_steps(raw_steps);

    let mut allocations: Vec<JobAllocation> = alloc_map
        .into_iter()
        .filter(|&(_, w)| w > 1e-9)
        .map(|((ji, e), work)| JobAllocation {
            job_index: ji,
            start: cuts[e],
            end: cuts[e + 1],
            work,
        })
        .collect();
    allocations.sort_by(|a, b| {
        a.job_index
            .cmp(&b.job_index)
            .then_with(|| a.start.total_cmp(&b.start))
    });

    JogProfile {
        steps,
        cuts,
        interval_rates: final_rate,
        allocations,
    }
}

/// Per-bucket share of the current jog target returned by [`split_now`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BucketSplit {
    /// Bucket name.
    pub bucket: String,
    /// Assigned jog rate in lanes (`x_i`).
    pub lanes: f64,
    /// Assigned jog rate in percentage points per hour (`x_i * b_i`).
    pub pct_per_hour: f64,
    /// Whether this bucket is pinned at its lane cap.
    pub at_cap: bool,
}

/// Split `target_total_lanes` (`g*(now)`) across currently-live buckets proportionally to each
/// bucket's own deadline rate: `x_i = min(c_i, L * q_i)` with `L` chosen so `sum_i x_i = target`.
pub fn split_now(buckets: &[Bucket], target_total_lanes: f64) -> Vec<BucketSplit> {
    let target = target_total_lanes.max(0.0);
    let rates: Vec<DeadlineRate> = buckets.iter().map(deadline_rate).collect();

    // Active buckets have remaining work and positive deadline rate.
    let mut sum_caps = 0.0;
    let mut all_capped = true;
    let mut max_q = 0.0_f64;
    let mut sum_q = 0.0_f64;
    for (b, dr) in buckets.iter().zip(&rates) {
        if dr.is_done || dr.lanes <= EPS {
            continue;
        }
        if dr.lanes.is_finite() {
            max_q = max_q.max(dr.lanes);
            sum_q += dr.lanes;
        }
        match b.lane_cap {
            Some(c) => sum_caps += c,
            None => all_capped = false,
        }
    }

    if target <= EPS || (sum_q <= EPS && !rates.iter().any(|r| r.lanes.is_infinite())) {
        return buckets
            .iter()
            .map(|b| BucketSplit {
                bucket: b.name.clone(),
                lanes: 0.0,
                pct_per_hour: 0.0,
                at_cap: false,
            })
            .collect();
    }

    // If total caps of live buckets <= target, every live bucket runs at its cap.
    if all_capped && sum_caps <= target + EPS {
        return buckets
            .iter()
            .zip(&rates)
            .map(|(b, dr)| {
                let lanes = if dr.is_done {
                    0.0
                } else {
                    b.lane_cap.unwrap_or(0.0)
                };
                BucketSplit {
                    bucket: b.name.clone(),
                    lanes,
                    pct_per_hour: lanes * b.lane_rate,
                    at_cap: !dr.is_done && b.lane_cap.is_some(),
                }
            })
            .collect();
    }

    // Find scale factor L >= 0 such that sum_i min(c_i, L * q_i) == target.
    let eval = |scale: f64| -> f64 {
        buckets
            .iter()
            .zip(&rates)
            .map(|(b, dr)| {
                if dr.is_done || dr.lanes <= EPS {
                    0.0
                } else {
                    let raw = if dr.lanes.is_infinite() {
                        f64::INFINITY
                    } else {
                        scale * dr.lanes
                    };
                    match b.lane_cap {
                        Some(c) => raw.min(c),
                        None => raw,
                    }
                }
            })
            .sum()
    };

    let mut hi = 1.0_f64.max(if sum_q > EPS { target / sum_q } else { 1.0 });
    while eval(hi) < target && hi < 1e12 {
        hi *= 2.0;
    }
    let mut lo = 0.0;
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if eval(mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let scale = 0.5 * (lo + hi);

    buckets
        .iter()
        .zip(&rates)
        .map(|(b, dr)| {
            if dr.is_done || dr.lanes <= EPS {
                return BucketSplit {
                    bucket: b.name.clone(),
                    lanes: 0.0,
                    pct_per_hour: 0.0,
                    at_cap: false,
                };
            }
            let raw = if dr.lanes.is_infinite() {
                f64::INFINITY
            } else {
                scale * dr.lanes
            };
            let (lanes, at_cap) = match b.lane_cap {
                Some(c) if raw >= c - 1e-6 => (c, true),
                _ => (raw, false),
            };
            BucketSplit {
                bucket: b.name.clone(),
                lanes,
                pct_per_hour: lanes * b.lane_rate,
                at_cap,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_bucket(
        name: &str,
        lane_rate: f64,
        used_pct: f64,
        hours_to_reset: f64,
        lane_cap: Option<f64>,
        work_classes: &[&str],
    ) -> Bucket {
        Bucket {
            name: name.to_string(),
            lane_rate,
            used_pct,
            hours_to_reset,
            margin_hours: DEFAULT_MARGIN_HOURS,
            lane_cap,
            work_classes: work_classes.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn four_bucket_fixture() -> Vec<Bucket> {
        vec![
            mk_bucket("agy-gemini", 0.20, 93.48, 26.44, Some(4.0), &["lane"]),
            mk_bucket("agy-3p", 0.50, 100.0, 37.11, Some(4.0), &["lane"]),
            mk_bucket(
                "claude",
                0.33,
                38.0,
                133.88,
                Some(4.0),
                &["lane", "coord", "review"],
            ),
            mk_bucket("codex", 0.47, 14.0, 157.01, Some(6.0), &["lane", "review"]),
        ]
    }

    /// Tiny deterministic xorshift64 PRNG for reproducible property tests.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn f64(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
        }
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.f64()
        }
    }

    // Test 2: Day-6 deadline, not reset (62% left with 133.88h to reset -> 0.564, not 0.463).
    #[test]
    fn test_2_day6_deadline_not_reset() {
        let claude = mk_bucket("claude", 0.33, 38.0, 133.88, Some(4.0), &["lane"]);
        let dr = deadline_rate(&claude);
        assert!(!dr.is_done);
        assert!(!dr.is_late);
        assert!(
            (dr.pct_per_hour - 0.564).abs() < 0.001,
            "got {}",
            dr.pct_per_hour
        );
        // Reset rate would have been 62 / 133.88 = 0.463.
        assert!((dr.pct_per_hour - 0.463).abs() > 0.09);
        assert!((dr.lanes - 1.71).abs() < 0.01, "got {}", dr.lanes);
    }

    // Test 3: Four-bucket reference fixture (deadline rates, ceiling table, floor 3.03,
    // jog 7.04, split 4.00 / 1.68 / 1.36 to two decimals).
    #[test]
    fn test_3_four_bucket_reference_fixture() {
        let buckets = four_bucket_fixture();

        // (a) Deadline rates
        let dr_gem = deadline_rate(&buckets[0]);
        assert!(dr_gem.is_late);
        assert!((dr_gem.pct_per_hour - 2.67).abs() < 0.01);
        assert!((dr_gem.lanes - 13.36).abs() < 0.05);
        assert!((dr_gem.reachable_day6_lane_hours - 9.76).abs() < 0.05);
        assert!((dr_gem.day7_spill_lane_hours - 22.84).abs() < 0.05);
        assert!((dr_gem.day7_lanes - 0.95).abs() < 0.01);
        assert!(dr_gem.expected_waste_lane_hours < 1e-6);

        let dr_3p = deadline_rate(&buckets[1]);
        assert!(dr_3p.is_done);

        let dr_cl = deadline_rate(&buckets[2]);
        assert!(!dr_cl.is_late);
        assert!((dr_cl.pct_per_hour - 0.564).abs() < 0.002);
        assert!((dr_cl.lanes - 1.71).abs() < 0.01);

        let dr_cx = deadline_rate(&buckets[3]);
        assert!(!dr_cx.is_late);
        assert!((dr_cx.pct_per_hour - 0.647).abs() < 0.002);
        assert!((dr_cx.lanes - 1.38).abs() < 0.01);

        // (c) Ceiling table and floor
        let actual_total = 0.4 + 2.03 + 4.96; // ~7.39 -> 7.4 lanes
        let gap = gap_ceiling(&buckets, actual_total);
        assert_eq!(gap.steps.len(), 8);
        assert!((gap.next_reset_gap_rate - 15.26).abs() < 0.05);
        assert_eq!(gap.next_reset_bucket.as_deref(), Some("agy-gemini"));
        assert!((gap.closed_form_ceiling_lanes - 7.68).abs() < 0.01);
        assert!((gap.ceiling_lanes - 7.68).abs() < 0.01);
        assert_eq!(gap.binding_bucket.as_deref(), Some("claude"));
        assert!((gap.binding_hours.unwrap() - 301.88).abs() < 0.02);
        assert!((gap.ratio - 0.96).abs() < 0.01);
        assert!((gap.next_reset_ratio - 0.48).abs() < 0.01);
        assert!((gap.supply_rate_lanes - 7.24).abs() < 0.02);

        let floor = finish_floor(&buckets);
        assert!((floor.floor_lanes - 3.03).abs() < 0.01, "got {:?}", floor);
        assert_eq!(floor.late_buckets, vec!["agy-gemini".to_string()]);

        // (d) Jog profile and split
        let (jobs, horizon) = jobs_for(&buckets);
        assert!((horizon - 325.01).abs() < 0.01);
        let prof = jog_profile(&jobs);
        assert_eq!(prof.steps.len(), 1, "expected flat jog: {:?}", prof.steps);
        assert!((prof.target_now() - 7.04).abs() < 0.01);
        assert_eq!(prof.next_step(), None);

        let split = split_now(&buckets, prof.target_now());
        let find = |name: &str| split.iter().find(|s| s.bucket == name).unwrap();
        assert!((find("agy-gemini").lanes - 4.00).abs() < 0.01);
        assert!(find("agy-gemini").at_cap);
        assert!((find("agy-gemini").pct_per_hour - 0.80).abs() < 0.01);
        assert!((find("agy-3p").lanes - 0.0).abs() < 1e-6);
        assert!((find("claude").lanes - 1.68).abs() < 0.01);
        assert!((find("codex").lanes - 1.36).abs() < 0.01);
        assert!((find("codex").pct_per_hour - 0.64).abs() < 0.01);
        let total_split: f64 = split.iter().map(|s| s.lanes).sum();
        assert!((total_split - prof.target_now()).abs() < 1e-5);
    }

    // Test 4: Step up when starved (1.95 then 6.31) and late spill when glutted.
    #[test]
    fn test_4_step_up_when_starved_and_late_spill_when_glutted() {
        // Scenario 1: Gemini and 3p empty, Claude and Codex at 90% used, uncapped.
        let starved = vec![
            mk_bucket("agy-gemini", 0.20, 100.0, 26.44, None, &["lane"]),
            mk_bucket("agy-3p", 0.50, 100.0, 37.11, None, &["lane"]),
            mk_bucket("claude", 0.33, 90.0, 133.88, None, &["lane"]),
            mk_bucket("codex", 0.47, 90.0, 157.01, None, &["lane"]),
        ];
        let (jobs_s, _) = jobs_for(&starved);
        let prof_s = jog_profile(&jobs_s);
        let yds_s = jog_profile_uncapped(&jobs_s);
        assert_eq!(prof_s.steps.len(), yds_s.len());
        assert!(prof_s.steps.len() >= 2, "steps: {:?}", prof_s.steps);
        assert!(
            (prof_s.steps[0].lanes - 1.95).abs() < 0.02,
            "first step: {:?}",
            prof_s.steps[0]
        );
        assert!((prof_s.steps[0].end - 26.44).abs() < 0.02);
        assert!(
            (prof_s.steps[1].lanes - 6.31).abs() < 0.02,
            "second step: {:?}",
            prof_s.steps[1]
        );

        // Scenario 2a (uncapped): Gemini only 40% used, 2.44h before day-6 -> ~123 lanes for 2.44h, then ~6.99.
        let glutted_uncapped = vec![
            mk_bucket("agy-gemini", 0.20, 40.0, 26.44, None, &["lane"]),
            mk_bucket("agy-3p", 0.50, 100.0, 37.11, None, &["lane"]),
            mk_bucket("claude", 0.33, 38.0, 133.88, None, &["lane"]),
            mk_bucket("codex", 0.47, 14.0, 157.01, None, &["lane"]),
        ];
        let (jobs_gu, _) = jobs_for(&glutted_uncapped);
        let prof_gu = jog_profile(&jobs_gu);
        assert!(prof_gu.steps.len() >= 2);
        assert!(
            (prof_gu.steps[0].lanes - 123.0).abs() < 0.5,
            "got {:?}",
            prof_gu.steps[0]
        );
        assert!(
            (prof_gu.steps[1].lanes - 6.99).abs() < 0.02,
            "got {:?}",
            prof_gu.steps[1]
        );

        // Scenario 2b (capped): Gemini 40% used with cap 4 -> LATE with day-7 spill job and expected waste.
        let glutted_capped = vec![
            mk_bucket("agy-gemini", 0.20, 40.0, 26.44, Some(4.0), &["lane"]),
            mk_bucket("agy-3p", 0.50, 100.0, 37.11, Some(4.0), &["lane"]),
            mk_bucket("claude", 0.33, 38.0, 133.88, Some(4.0), &["lane"]),
            mk_bucket("codex", 0.47, 14.0, 157.01, Some(6.0), &["lane"]),
        ];
        let dr = deadline_rate(&glutted_capped[0]);
        assert!(dr.is_late);
        assert!(dr.day7_spill_lane_hours > 0.0);
        assert!(dr.expected_waste_lane_hours > 0.0);
        let (jobs_gc, _) = jobs_for(&glutted_capped);
        assert!(jobs_gc
            .iter()
            .any(|j| j.bucket == "agy-gemini" && j.is_day7));
        let prof_gc = jog_profile(&jobs_gc);
        assert_valid_schedule(&jobs_gc, &prof_gc);
    }

    fn assert_valid_schedule(jobs: &[Job], prof: &JogProfile) {
        let mut by_job = vec![0.0_f64; jobs.len()];
        let mut iv_totals: HashMap<usize, f64> = HashMap::new();
        for alloc in &prof.allocations {
            let j = &jobs[alloc.job_index];
            let len = alloc.end - alloc.start;
            assert!(len > 0.0);
            assert!(
                alloc.start >= j.release - 1e-6 && alloc.end <= j.deadline + 1e-6,
                "allocation [{}, {}] outside job [{}, {}]",
                alloc.start,
                alloc.end,
                j.release,
                j.deadline
            );
            assert!(alloc.work >= -1e-9);
            if let Some(c) = j.cap {
                assert!(
                    alloc.work <= c * len + 1e-5,
                    "job {} exceeded cap: work={} > cap*len={}",
                    alloc.job_index,
                    alloc.work,
                    c * len
                );
            }
            by_job[alloc.job_index] += alloc.work;
            let e = prof
                .cuts
                .iter()
                .position(|&t| (t - alloc.start).abs() <= 1e-6)
                .expect("cut start exists");
            *iv_totals.entry(e).or_insert(0.0) += alloc.work;
        }
        for (ji, j) in jobs.iter().enumerate() {
            if j.work > EPS && j.deadline > j.release + EPS {
                assert!(
                    (by_job[ji] - j.work).abs() <= 1e-4 * j.work.max(1.0),
                    "job {ji} work mismatch: got {}, expected {}",
                    by_job[ji],
                    j.work
                );
            }
        }
        for e in 0..prof.interval_rates.len() {
            let len = prof.cuts[e + 1] - prof.cuts[e];
            let rate = iv_totals.get(&e).copied().unwrap_or(0.0) / len;
            assert!(
                (rate - prof.interval_rates[e]).abs() <= 1e-4 * prof.interval_rates[e].max(1.0),
                "interval {e} rate mismatch: alloc={rate}, reported={}",
                prof.interval_rates[e]
            );
        }
    }

    // Test 5: Flow form equals three-step YDS on random uncapped inputs, and every capped
    // schedule finishes every job inside its window and under its cap.
    #[test]
    fn test_5_flow_matches_yds_and_respects_caps() {
        let mut rng = Rng(0x5EED_C0DE_1234_5678);

        // 40 random uncapped instances: flow form == YDS.
        for trial in 0..40 {
            let n_buckets = 2 + (rng.next_u64() % 4) as usize;
            let buckets: Vec<Bucket> = (0..n_buckets)
                .map(|i| {
                    mk_bucket(
                        &format!("b{i}"),
                        rng.range(0.15, 0.8),
                        rng.range(0.0, 100.0),
                        rng.range(5.0, 165.0),
                        None,
                        &["lane"],
                    )
                })
                .collect();
            let (jobs, _) = jobs_for(&buckets);
            let flow_prof = jog_profile(&jobs);
            let yds_steps = jog_profile_uncapped(&jobs);
            assert_valid_schedule(&jobs, &flow_prof);

            // Compare step functions at every midpoint of elementary intervals.
            for e in 0..flow_prof.interval_rates.len() {
                let mid = 0.5 * (flow_prof.cuts[e] + flow_prof.cuts[e + 1]);
                let yds_r = yds_steps
                    .iter()
                    .find(|s| mid >= s.start - 1e-6 && mid <= s.end + 1e-6)
                    .map(|s| s.lanes)
                    .unwrap_or(0.0);
                let flow_r = flow_prof.interval_rates[e];
                assert!(
                    (flow_r - yds_r).abs() <= 1e-3 * yds_r.max(1.0),
                    "trial {trial} at t={mid}: flow={flow_r} != yds={yds_r}\nflow={:?}\nyds={:?}",
                    flow_prof.steps,
                    yds_steps
                );
            }
        }

        // 40 random capped instances (including tight caps and Codex-at-90% style cases).
        for _ in 0..40 {
            let n_buckets = 2 + (rng.next_u64() % 4) as usize;
            let buckets: Vec<Bucket> = (0..n_buckets)
                .map(|i| {
                    mk_bucket(
                        &format!("c{i}"),
                        rng.range(0.2, 0.7),
                        rng.range(0.0, 100.0),
                        rng.range(3.0, 165.0),
                        Some(rng.range(1.5, 6.0)),
                        &["lane"],
                    )
                })
                .collect();
            let (jobs, _) = jobs_for(&buckets);
            let prof = jog_profile(&jobs);
            assert_valid_schedule(&jobs, &prof);
        }

        // Specific hard case mentioned in spec appendix: Codex at 90% used with caps.
        let hard = vec![
            mk_bucket("agy-gemini", 0.20, 93.48, 26.44, Some(4.0), &["lane"]),
            mk_bucket("agy-3p", 0.50, 100.0, 37.11, Some(4.0), &["lane"]),
            mk_bucket("claude", 0.33, 38.0, 133.88, Some(4.0), &["lane"]),
            mk_bucket("codex", 0.47, 90.0, 157.01, Some(6.0), &["lane"]),
        ];
        let (jobs_h, _) = jobs_for(&hard);
        let prof_h = jog_profile(&jobs_h);
        assert_valid_schedule(&jobs_h, &prof_h);
    }

    // Test 6: Evenness: on random inputs, no feasible random perturbation of the schedule has a
    // lower peak, a higher trough, or a lower variance.
    #[test]
    fn test_6_evenness_beats_random_perturbations() {
        let mut rng = Rng(0xA1B2_C3D4_E5F6_7890);

        for trial in 0..25 {
            let capped = trial % 2 == 1;
            let buckets: Vec<Bucket> = (0..3)
                .map(|i| {
                    mk_bucket(
                        &format!("e{i}"),
                        rng.range(0.25, 0.7),
                        rng.range(5.0, 95.0),
                        rng.range(10.0, 160.0),
                        if capped {
                            Some(rng.range(2.0, 5.0))
                        } else {
                            None
                        },
                        &["lane"],
                    )
                })
                .collect();
            let (jobs, _) = jobs_for(&buckets);
            let prof = jog_profile(&jobs);
            assert_valid_schedule(&jobs, &prof);

            let m = prof.interval_rates.len();
            if m < 2 {
                continue;
            }
            let lens: Vec<f64> = (0..m).map(|e| prof.cuts[e + 1] - prof.cuts[e]).collect();
            let total_t: f64 = lens.iter().sum();

            // Build job x interval work matrix.
            let mut work = vec![vec![0.0_f64; m]; jobs.len()];
            for a in &prof.allocations {
                let e = prof
                    .cuts
                    .iter()
                    .position(|&t| (t - a.start).abs() <= 1e-6)
                    .unwrap();
                work[a.job_index][e] += a.work;
            }

            let stats = |rates: &[f64]| -> (f64, f64, f64) {
                let peak = rates.iter().copied().fold(0.0_f64, f64::max);
                let trough = rates.iter().copied().fold(f64::INFINITY, f64::min);
                let mean = rates.iter().zip(&lens).map(|(r, l)| r * l).sum::<f64>() / total_t;
                let var = rates
                    .iter()
                    .zip(&lens)
                    .map(|(r, l)| (r - mean).powi(2) * l)
                    .sum::<f64>()
                    / total_t;
                (peak, trough, var)
            };

            let (opt_peak, opt_trough, opt_var) = stats(&prof.interval_rates);

            // Try 50 random feasible perturbations by shifting work between two intervals of the same job.
            for _ in 0..50 {
                let mut pert_work = work.clone();
                for _ in 0..5 {
                    let ji = (rng.next_u64() as usize) % jobs.len();
                    let j = &jobs[ji];
                    let valid_e: Vec<usize> = (0..m)
                        .filter(|&e| {
                            prof.cuts[e] >= j.release - EPS && prof.cuts[e + 1] <= j.deadline + EPS
                        })
                        .collect();
                    if valid_e.len() < 2 {
                        continue;
                    }
                    let e1 = valid_e[(rng.next_u64() as usize) % valid_e.len()];
                    let e2 = valid_e[(rng.next_u64() as usize) % valid_e.len()];
                    if e1 == e2 {
                        continue;
                    }
                    let max_send = pert_work[ji][e1];
                    let cap_room = match j.cap {
                        Some(c) => (c * lens[e2] - pert_work[ji][e2]).max(0.0),
                        None => f64::INFINITY,
                    };
                    let max_shift = max_send.min(cap_room);
                    if max_shift > 1e-6 {
                        let delta = max_shift * rng.range(0.05, 0.9);
                        pert_work[ji][e1] -= delta;
                        pert_work[ji][e2] += delta;
                    }
                }
                let pert_rates: Vec<f64> = (0..m)
                    .map(|e| (0..jobs.len()).map(|ji| pert_work[ji][e]).sum::<f64>() / lens[e])
                    .collect();
                let (p_peak, p_trough, p_var) = stats(&pert_rates);
                assert!(
                    p_peak >= opt_peak - 1e-4,
                    "trial {trial}: perturbation lowered peak {p_peak} < {opt_peak}"
                );
                assert!(
                    p_trough <= opt_trough + 1e-4,
                    "trial {trial}: perturbation raised trough {p_trough} > {opt_trough}"
                );
                assert!(
                    p_var >= opt_var - 1e-4,
                    "trial {trial}: perturbation lowered variance {p_var} < {opt_var}"
                );
            }
        }
    }

    // Test 7: Gap analysis: burn above ceiling yields ratio > 1 and exact dark interval;
    // simulated ceiling never exceeds closed-form ceiling.
    #[test]
    fn test_7_gap_dark_interval_and_simulated_bound() {
        let buckets = four_bucket_fixture();
        // Burn 10.0 lanes > ceiling 7.68 -> hits Claude's reset at 133.88h (Sup=1103.5 < 1338.8)!
        let gap = gap_ceiling(&buckets, 10.0);
        assert!(gap.ratio > 1.0);
        assert!(gap.simulated_ceiling_lanes <= gap.closed_form_ceiling_lanes + 1e-9);
        assert_eq!(gap.binding_bucket.as_deref(), Some("claude"));
        assert!((gap.binding_hours.unwrap() - 133.88).abs() < 0.02);
        // Dark hours = 133.88 - 1103.46 / 10.0 = 23.53h
        let expected_dark = 133.88 - (32.6 + 187.8788 + 182.9787 + 500.0 + 200.0) / 10.0;
        assert!(
            (gap.dark_hours - expected_dark).abs() < 0.05,
            "dark_hours={} expected={}",
            gap.dark_hours,
            expected_dark
        );
        assert!((gap.dark_end_hours.unwrap() - 133.88).abs() < 0.02);
        assert!((gap.dark_start_hours.unwrap() - (133.88 - gap.dark_hours)).abs() < 0.02);

        // Low lane cap forces allowance to expire unused -> simulated ceiling strictly < closed-form.
        let tight_cap = vec![
            mk_bucket("fast-reset", 0.50, 0.0, 10.0, Some(1.0), &["lane"]), // 200 lh, cap 1 -> only 10 usable before reset!
            mk_bucket("slow-reset", 0.50, 50.0, 100.0, Some(10.0), &["lane"]), // 100 lh
        ];
        let g2 = gap_ceiling(&tight_cap, 2.0);
        assert!(
            g2.simulated_ceiling_lanes < g2.closed_form_ceiling_lanes - 0.1,
            "sim={} closed={}",
            g2.simulated_ceiling_lanes,
            g2.closed_form_ceiling_lanes
        );
        assert!((g2.ceiling_lanes - g2.simulated_ceiling_lanes).abs() < 1e-9);
    }

    // Test 8: Pick respects work class, existing lanes, and tie-breaking.
    #[test]
    fn test_8_pick_respects_work_class_and_existing_lanes() {
        let buckets = four_bucket_fixture();
        let mut actual = HashMap::new();
        actual.insert("agy-gemini".into(), 0.4);
        actual.insert("claude".into(), 2.03);
        actual.insert("codex".into(), 4.96);

        // Lane request picks agy-gemini (deficit +3.6); claude and codex are full; agy-3p empty.
        let p_lane = pick(&buckets, "lane", &actual, None);
        assert_eq!(p_lane.bucket.as_deref(), Some("agy-gemini"));
        assert!((p_lane.deficit_lanes - 3.6).abs() < 0.05);
        assert!(p_lane.at_cap);
        assert_eq!(p_lane.full, vec!["claude".to_string(), "codex".to_string()]);
        assert_eq!(p_lane.empty, vec!["agy-3p".to_string()]);

        // Coordination-only request NEVER returns agy-gemini (lane-only) or codex (lane+review).
        // With claude already on/over pace (2.03 > 1.71), coord returns None with claude in full.
        let p_coord_full = pick(&buckets, "coord", &actual, None);
        assert_eq!(p_coord_full.bucket, None);
        assert_eq!(p_coord_full.full, vec!["claude".to_string()]);

        // With claude under-burning (0.5 < 1.71), coord picks claude.
        let mut under_actual = actual.clone();
        under_actual.insert("claude".into(), 0.5);
        let p_coord = pick(&buckets, "coord", &under_actual, None);
        assert_eq!(p_coord.bucket.as_deref(), Some("claude"));
        assert!((p_coord.deficit_lanes - (1.71 - 0.5)).abs() < 0.02);

        // Tie-break: two buckets with equal deficit pick the earlier day-6 mark.
        let tied = vec![
            mk_bucket("later", 1.0, 50.0, 74.0, None, &["lane"]), // d6=50h, q=1.0
            mk_bucket("earlier", 1.0, 75.0, 49.0, None, &["lane"]), // d6=25h, q=1.0
        ];
        let p_tie = pick(&tied, "lane", &HashMap::new(), None);
        assert_eq!(p_tie.bucket.as_deref(), Some("earlier"));
    }
}
