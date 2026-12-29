//! Lease arithmetic and the teardown timeline (design section 7).
//!
//! `O` is our lease, `G` the platform's guaranteed-until time and `C` an optional ceiling. The
//! only platform time the timeline relies on is `G`; a guarantee does not imply a ceiling.

use super::policy::PlacementPolicy;
use super::types::{Reason, Secs};
use serde::{Deserialize, Serialize};

/// What kind of expiry a backend reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum ExpiryKind {
    /// A guaranteed-until time is reported (a ceiling may be too).
    Guaranteed,
    /// Only a not-later-than ceiling is reported.
    NotLaterThan,
    /// Nothing is reported.
    Unreported,
}

/// The platform's expiry for one reservation, in the node clock's domain once translated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Expiry {
    /// Which of the times below the backend vouches for.
    pub(crate) kind: ExpiryKind,
    /// `G`.
    pub(crate) guaranteed_until: Option<Secs>,
    /// `C`.
    pub(crate) not_later_than: Option<Secs>,
}

impl Expiry {
    /// Resolve the guaranteed time `G` the timeline may rely on, or say why there is none.
    pub(crate) fn guarantee(&self, policy: &PlacementPolicy) -> Result<Secs, Reason> {
        match (self.kind, self.guaranteed_until, self.not_later_than) {
            (ExpiryKind::Guaranteed, Some(g), _) => Ok(g),
            (ExpiryKind::NotLaterThan, _, Some(c)) => match policy.haircut {
                Some(haircut) => Ok(c - haircut),
                None => Err(Reason::PlatformExpiryNotGuaranteed),
            },
            _ => Err(Reason::PlatformExpiryUnreported),
        }
    }
}

/// The harvest margin's parts, recorded in the lease so a changed policy cannot re-read it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Margin {
    /// Freeze the lane and verify its holders.
    pub(crate) quiesce: Secs,
    /// The export call.
    pub(crate) export: Secs,
    /// Delete the lane roots.
    pub(crate) delete: Secs,
    /// Verify zero bytes.
    pub(crate) verify: Secs,
    /// The journal harvest.
    pub(crate) harvest: Secs,
    /// Residual uncertainty plus the clock-step allowance.
    pub(crate) skew: Secs,
}

impl Margin {
    /// The margin from a policy.
    pub(crate) fn from_policy(policy: &PlacementPolicy) -> Self {
        Self {
            quiesce: policy.quiesce,
            export: policy.export,
            delete: policy.delete,
            verify: policy.verify,
            harvest: policy.harvest,
            skew: policy.skew(),
        }
    }

    /// `M`.
    pub(crate) fn total(&self) -> Secs {
        self.quiesce + self.export + self.delete + self.verify + self.harvest + self.skew
    }
}

/// The phases of one teardown, in offsets from its start `T0`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Timeline {
    /// `T0`.
    pub(crate) start: Secs,
    /// The lane is warned this early, for an expiry-driven teardown only.
    pub(crate) warn: Secs,
    /// The fence and its holders are verified by here.
    pub(crate) quiesce_end: Secs,
    /// The export hook's deadline.
    pub(crate) export_deadline: Secs,
    /// Delete runs from the export deadline to here, only on `Exported`.
    pub(crate) delete_end: Secs,
    /// Verify ends here.
    pub(crate) verify_end: Secs,
    /// The journal harvest ends here.
    pub(crate) harvest_end: Secs,
    /// The spare skew window ends here, which is the horizon.
    pub(crate) end: Secs,
}

/// Where `now` sits in a teardown timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    /// Before the warning.
    Live,
    /// Warned, and teardown has not begun.
    Warned,
    /// Freezing the lane.
    Quiesce,
    /// Exporting.
    Export,
    /// Deleting, if the export finished.
    Delete,
    /// Verifying.
    Verify,
    /// Harvesting the journal.
    Harvest,
    /// The spare window.
    Spare,
    /// Past the horizon.
    Past,
}

impl Timeline {
    /// Which phase `now` falls in.
    pub(crate) fn phase_at(&self, now: Secs) -> Phase {
        if now < self.warn {
            Phase::Live
        } else if now < self.start {
            Phase::Warned
        } else if now < self.quiesce_end {
            Phase::Quiesce
        } else if now < self.export_deadline {
            Phase::Export
        } else if now < self.delete_end {
            Phase::Delete
        } else if now < self.verify_end {
            Phase::Verify
        } else if now < self.harvest_end {
            Phase::Harvest
        } else if now < self.end {
            Phase::Spare
        } else {
            Phase::Past
        }
    }
}

/// One lease revision, as written to the node.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Lease {
    /// The incarnation this lease times. A lease file that names another one (left behind by an
    /// earlier incarnation on the same directory, or planted) is never what a teardown runs on.
    pub(crate) incarnation: String,
    /// `O`.
    pub(crate) ours: Secs,
    /// `G`.
    pub(crate) guaranteed_until: Secs,
    /// `C`, when the platform reports one.
    pub(crate) not_later_than: Option<Secs>,
    /// `E`, when teardown starts.
    pub(crate) effective: Secs,
    /// Bumped by every renewal or earlier move, so a node never relies on a lease it has not
    /// durably received.
    pub(crate) revision: u64,
    /// The margin this revision was judged with. Re-measuring skew does not change it.
    pub(crate) margin: Margin,
}

impl Lease {
    /// The horizon `H = min(O, G)`.
    pub(crate) fn horizon(&self) -> Secs {
        self.ours.min(self.guaranteed_until)
    }

    /// Judge a grant: refuse an expiry the timeline cannot rely on, and a lease that leaves no
    /// useful lane time after the margin.
    pub(crate) fn grant(
        now: Secs,
        policy: &PlacementPolicy,
        expiry: &Expiry,
        incarnation: &str,
    ) -> Result<Self, Reason> {
        let guaranteed_until = expiry.guarantee(policy)?;
        let ours = now + policy.lane_lease;
        let margin = Margin::from_policy(policy);
        let lease = Self {
            incarnation: incarnation.to_owned(),
            ours,
            guaranteed_until,
            not_later_than: expiry.not_later_than,
            effective: ours.min(guaranteed_until) - margin.total(),
            revision: 1,
            margin,
        };
        if lease.effective - now < policy.min_useful {
            return Err(Reason::LeaseTooShort);
        }
        Ok(lease)
    }

    /// The teardown timeline from start `t0`: `effective` for an expiry, `now` for an early stop.
    pub(crate) fn timeline(&self, t0: Secs, warn_lead: Secs) -> Timeline {
        let quiesce_end = t0 + self.margin.quiesce;
        let export_deadline = quiesce_end + self.margin.export;
        let delete_end = export_deadline + self.margin.delete;
        let verify_end = delete_end + self.margin.verify;
        let harvest_end = verify_end + self.margin.harvest;
        Timeline {
            start: t0,
            warn: t0 - warn_lead,
            quiesce_end,
            export_deadline,
            delete_end,
            verify_end,
            harvest_end,
            end: harvest_end + self.margin.skew,
        }
    }

    /// The timeline of expiry-driven teardown.
    pub(crate) fn expiry_timeline(&self, policy: &PlacementPolicy) -> Timeline {
        self.timeline(self.effective, policy.warn_lead)
    }

    /// Apply a renewal on the node, which rechecks against its own clock at apply time.
    pub(crate) fn renew(
        &self,
        node_now: Secs,
        new_ours: Secs,
        policy: &PlacementPolicy,
    ) -> Result<Self, Reason> {
        if node_now >= self.effective {
            return Err(Reason::RenewalAfterTeardown);
        }
        if new_ours > self.guaranteed_until {
            return Err(Reason::RenewalBeyondPlatform);
        }
        let effective = new_ours.min(self.guaranteed_until) - self.margin.total();
        if effective - node_now < policy.min_useful {
            return Err(Reason::RenewalTooLate);
        }
        Ok(Self {
            ours: new_ours,
            effective,
            revision: self.revision + 1,
            ..self.clone()
        })
    }

    /// The same lease with every instant moved into another clock domain.
    pub(crate) fn shift(&self, offset: Secs) -> Self {
        Self {
            ours: self.ours + offset,
            guaranteed_until: self.guaranteed_until + offset,
            not_later_than: self.not_later_than.map(|c| c + offset),
            effective: self.effective + offset,
            ..self.clone()
        }
    }

    /// A clock step larger than the allowance moves teardown earlier by a new revision: the
    /// margin is fixed per revision, so a re-measurement alone never moves an armed teardown.
    pub(crate) fn with_skew(
        &self,
        node_now: Secs,
        skew: Secs,
        policy: &PlacementPolicy,
    ) -> Result<Self, Reason> {
        policy.check_skew(skew)?;
        let margin = Margin {
            skew,
            ..self.margin
        };
        let effective = (self.horizon() - margin.total()).max(node_now);
        Ok(Self {
            effective: effective.min(self.effective),
            revision: self.revision + 1,
            margin,
            ..self.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The incarnation these tests grant for.
    const INC: &str = "inc-lease";

    fn grant(now: Secs, policy: &PlacementPolicy, expiry: &Expiry) -> Result<Lease, Reason> {
        Lease::grant(now, policy, expiry, INC)
    }

    const HOUR: Secs = 3600;
    const MIN: Secs = 60;

    fn guaranteed(g: Secs) -> Expiry {
        Expiry {
            kind: ExpiryKind::Guaranteed,
            guaranteed_until: Some(g),
            not_later_than: None,
        }
    }

    /// The design's worked example, the only test that hard-codes policy numbers: ours 24 h,
    /// platform guarantee 24 h granted at 09:00, margin 46 min.
    #[test]
    fn timeline_matches_the_worked_example() {
        let policy = PlacementPolicy::proposal();
        assert_eq!(policy.margin(), 46 * MIN);
        let granted_at = 9 * HOUR; // 09:00 on day one, as seconds since midnight
        let lease = grant(granted_at, &policy, &guaranteed(granted_at + 24 * HOUR)).unwrap();
        let day = 24 * HOUR;
        assert_eq!(lease.horizon(), 9 * HOUR + day);
        assert_eq!(
            lease.effective,
            day + 8 * HOUR + 14 * MIN,
            "E is 08:14 next day"
        );
        let timeline = lease.expiry_timeline(&policy);
        let hhmm = |secs: Secs| (secs - day) / HOUR * 100 + (secs - day) % HOUR / MIN;
        assert_eq!(hhmm(timeline.warn), 744);
        assert_eq!(hhmm(timeline.start), 814);
        assert_eq!(hhmm(timeline.quiesce_end), 819);
        assert_eq!(hhmm(timeline.export_deadline), 839);
        assert_eq!(hhmm(timeline.delete_end), 849);
        assert_eq!(hhmm(timeline.verify_end), 854);
        assert_eq!(hhmm(timeline.harvest_end), 855);
        assert_eq!(
            hhmm(timeline.end),
            900,
            "the spare skew window ends at the horizon"
        );
    }

    #[test]
    fn lease_arithmetic_properties() {
        let policy = PlacementPolicy::proposal();
        let margin = policy.margin();
        let now = 1_000;
        let mut granted = 0;
        for ours_hours in [1, 2, 6, 24, 72] {
            for guarantee_hours in [1, 2, 3, 6, 24, 100] {
                let mut p = policy.clone();
                p.lane_lease = ours_hours * HOUR;
                let g = now + guarantee_hours * HOUR;
                match grant(now, &p, &guaranteed(g)) {
                    Ok(lease) => {
                        granted += 1;
                        let horizon = (now + p.lane_lease).min(g);
                        assert_eq!(lease.horizon(), horizon);
                        assert_eq!(lease.effective, horizon - margin);
                        assert!(lease.effective <= horizon - margin);
                        assert!(lease.effective - now >= p.min_useful);
                        let timeline = lease.expiry_timeline(&p);
                        assert_eq!(timeline.end, horizon, "the phases fit exactly inside H");
                        assert!(timeline.start < timeline.quiesce_end);
                        assert!(timeline.quiesce_end < timeline.export_deadline);
                        assert!(timeline.export_deadline < timeline.delete_end);
                        assert!(timeline.delete_end < timeline.verify_end);
                        assert!(
                            timeline.verify_end < timeline.harvest_end
                                && timeline.harvest_end < timeline.end
                        );
                    }
                    Err(reason) => {
                        assert_eq!(reason, Reason::LeaseTooShort);
                        let horizon = (now + p.lane_lease).min(g);
                        assert!(horizon - margin - now < p.min_useful);
                    }
                }
            }
        }
        assert!(
            granted > 10,
            "the grid must exercise grants as well as refusals"
        );
    }

    #[test]
    fn a_grant_at_the_boundary_is_judged_exactly() {
        let policy = PlacementPolicy::proposal();
        let now = 500;
        let need = policy.margin() + policy.min_useful;
        assert!(grant(now, &policy, &guaranteed(now + need)).is_ok());
        assert_eq!(
            grant(now, &policy, &guaranteed(now + need - 1)).unwrap_err(),
            Reason::LeaseTooShort
        );
    }

    #[test]
    fn only_a_guarantee_drives_the_timeline() {
        let policy = PlacementPolicy::proposal();
        let now = 0;
        let unreported = Expiry {
            kind: ExpiryKind::Unreported,
            guaranteed_until: None,
            not_later_than: None,
        };
        assert_eq!(
            grant(now, &policy, &unreported).unwrap_err(),
            Reason::PlatformExpiryUnreported
        );
        let ceiling_only = Expiry {
            kind: ExpiryKind::NotLaterThan,
            guaranteed_until: None,
            not_later_than: Some(48 * HOUR),
        };
        assert_eq!(
            grant(now, &policy, &ceiling_only).unwrap_err(),
            Reason::PlatformExpiryNotGuaranteed
        );
        let mut allowed = policy.clone();
        allowed.haircut = Some(6 * HOUR);
        let lease = grant(now, &allowed, &ceiling_only).unwrap();
        assert_eq!(
            lease.guaranteed_until,
            42 * HOUR,
            "G is the ceiling less the haircut"
        );
        assert_eq!(lease.not_later_than, Some(48 * HOUR));
        // A guarantee with no ceiling is fine, and implies no ceiling.
        let lease = grant(now, &policy, &guaranteed(30 * HOUR)).unwrap();
        assert_eq!(lease.not_later_than, None);
        // A "guaranteed" answer with no time in it is unreported, not trusted.
        let hollow = Expiry {
            kind: ExpiryKind::Guaranteed,
            guaranteed_until: None,
            not_later_than: None,
        };
        assert_eq!(
            grant(now, &policy, &hollow).unwrap_err(),
            Reason::PlatformExpiryUnreported
        );
    }

    #[test]
    fn renewal_is_judged_by_the_node_at_apply_time() {
        let policy = PlacementPolicy::proposal();
        let now = 0;
        let lease = grant(now, &policy, &guaranteed(48 * HOUR)).unwrap();
        assert_eq!(
            lease.horizon(),
            policy.lane_lease,
            "ours binds, not the platform"
        );
        let renewed = lease.renew(now + HOUR, 30 * HOUR, &policy).unwrap();
        assert_eq!(renewed.revision, lease.revision + 1);
        assert_eq!(renewed.effective, 30 * HOUR - policy.margin());
        assert_eq!(
            lease.renew(now + HOUR, 49 * HOUR, &policy).unwrap_err(),
            Reason::RenewalBeyondPlatform,
            "nothing extends G"
        );
        assert_eq!(
            lease
                .renew(lease.effective, 30 * HOUR, &policy)
                .unwrap_err(),
            Reason::RenewalAfterTeardown,
            "valid at send, invalid at apply once teardown has begun"
        );
        // A renewal that extends the lease but arrives so late that it still leaves too little
        // useful time is refused: the node is already nearly out of time.
        let mut short = policy.clone();
        short.lane_lease = 2 * HOUR;
        let short_lease = grant(now, &short, &guaranteed(48 * HOUR)).unwrap();
        let almost_out = short_lease.effective - 1;
        assert_eq!(
            short_lease
                .renew(almost_out, short_lease.ours + 1, &short)
                .unwrap_err(),
            Reason::RenewalTooLate
        );
        // Early enough, the same extension is allowed.
        assert!(short_lease
            .renew(now, short_lease.ours + HOUR, &short)
            .is_ok());
    }

    #[test]
    fn a_clock_step_moves_effective_earlier_by_revision_only() {
        let policy = PlacementPolicy::proposal();
        let lease = grant(0, &policy, &guaranteed(24 * HOUR)).unwrap();
        let bigger = lease
            .with_skew(HOUR, policy.skew() + 20 * MIN, &policy)
            .unwrap();
        assert_eq!(bigger.revision, lease.revision + 1);
        assert_eq!(bigger.effective, lease.effective - 20 * MIN);
        assert_eq!(bigger.horizon(), lease.horizon());
        // The measured margin of the old revision is untouched by re-measuring.
        assert_eq!(lease.margin.skew, policy.skew());
    }

    #[test]
    fn skew_includes_one_poll_interval_and_a_margin_without_it_is_refused() {
        let policy = PlacementPolicy::proposal();
        assert_eq!(
            policy.skew(),
            policy.skew_residual + policy.skew_step + policy.poll_interval
        );
        let lease = grant(0, &policy, &guaranteed(24 * HOUR)).unwrap();
        // A revision that leaves out the timer's lateness is refused, never applied.
        let without = policy.skew_residual + policy.skew_step;
        assert_eq!(
            lease.with_skew(HOUR, without, &policy).unwrap_err(),
            Reason::MarginExcludesLateness
        );
        // A slower timer needs a bigger margin: the same revision is refused under it.
        let slow = PlacementPolicy {
            poll_interval: policy.poll_interval * 4,
            ..policy.clone()
        };
        assert_eq!(
            lease.with_skew(HOUR, policy.skew(), &slow).unwrap_err(),
            Reason::MarginExcludesLateness
        );
    }

    #[test]
    fn phases_are_told_apart() {
        let policy = PlacementPolicy::proposal();
        let lease = grant(0, &policy, &guaranteed(24 * HOUR)).unwrap();
        let timeline = lease.expiry_timeline(&policy);
        assert_eq!(timeline.phase_at(timeline.warn - 1), Phase::Live);
        assert_eq!(timeline.phase_at(timeline.warn), Phase::Warned);
        assert_eq!(timeline.phase_at(timeline.start), Phase::Quiesce);
        assert_eq!(timeline.phase_at(timeline.quiesce_end), Phase::Export);
        assert_eq!(timeline.phase_at(timeline.export_deadline), Phase::Delete);
        assert_eq!(timeline.phase_at(timeline.delete_end), Phase::Verify);
        assert_eq!(timeline.phase_at(timeline.verify_end), Phase::Harvest);
        assert_eq!(timeline.phase_at(timeline.harvest_end), Phase::Spare);
        assert_eq!(timeline.phase_at(timeline.end), Phase::Past);
        // An early stop runs the same table from its own start.
        let early = lease.timeline(5 * HOUR, policy.warn_lead);
        assert_eq!(
            early.export_deadline - early.start,
            policy.quiesce + policy.export
        );
    }
}
