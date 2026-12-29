//! The numbers a placement uses. Every one lives here; the design's budgets, lease and windows
//! are proposals, unmeasured, and a test may hard-code one only in the worked-example test.

use super::channel::{ChannelConfig, ColdHome, StoreSeed};
use super::types::{Reason, Secs};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MIB: u64 = 1024 * 1024;

/// One envspec the policy accepts: where its checkout lives and what repository it carries.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct EnvSpec {
    /// Absolute root of the checkout the envspec provides.
    pub(crate) checkout_root: String,
    /// The repository the checkout carries.
    pub(crate) repo: String,
    /// The base commit the plan expects it at.
    pub(crate) base: String,
}

/// The placement policy: the `placement` table of the one pool file, once that exists.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct PlacementPolicy {
    /// Our lane lease, from start.
    pub(crate) lane_lease: Secs,
    /// Budget to freeze the lane and verify its holders.
    pub(crate) quiesce: Secs,
    /// Budget for the export call.
    pub(crate) export: Secs,
    /// Budget to delete the lane roots.
    pub(crate) delete: Secs,
    /// Budget to verify zero bytes.
    pub(crate) verify: Secs,
    /// Residual clock-measurement uncertainty.
    pub(crate) skew_residual: Secs,
    /// Allowance for a clock step the measured offset cannot predict.
    pub(crate) skew_step: Secs,
    /// How long `begin` waits for the reaper's acknowledgement before establish gives up.
    pub(crate) begin_wait: Secs,
    /// How long before teardown the lane is warned.
    pub(crate) warn_lead: Secs,
    /// The least useful lane time a lease may leave after the margin.
    pub(crate) min_useful: Secs,
    /// The longest the node timer may sleep, which bounds how long an inbox request can wait.
    pub(crate) poll_interval: Secs,
    /// How long `stop` waits for the node's typed outcome.
    pub(crate) stop_wait: Secs,
    /// A slot never marked live is swept this long after its contract was written.
    pub(crate) sweep_after: Secs,
    /// How long an unknown platform answer may stand before it becomes an ask.
    pub(crate) doubt_budget: Secs,
    /// A reading older than this is a stale gap.
    pub(crate) age_limit: Secs,
    /// Bytes preallocated for the contract on a bounded pool.
    pub(crate) contract_headroom_bytes: u64,
    /// Budget for the journal harvest, spent after the window and outside `min_export_window`.
    pub(crate) harvest: Secs,
    /// When set, a not-later-than expiry is accepted with this much taken off.
    pub(crate) haircut: Option<Secs>,
    /// The least a window may have left to make a call at all.
    pub(crate) min_export_window: Secs,
    /// How many calls one window may make: the first attempt and its continuations after a spent
    /// answer.
    pub(crate) export_calls_per_window: u32,
    /// How many attempts' detail the row keeps.
    pub(crate) export_attempt_detail: u32,
    /// After the horizon, a window opens only this often.
    pub(crate) stranded_retry: Secs,
    /// Windows in a row that close spent before one ask is raised.
    pub(crate) spent_ask_after: u32,
    /// Windows in a row with the same refusal before one ask is raised.
    pub(crate) refusal_ask_after: u32,
    /// How long exported objects are kept, from the teardown start: the pinned `expires_at`.
    pub(crate) salvage_retention: Secs,
    /// Bytes of the contract headroom reserved for the node-local assignment store.
    pub(crate) export_store_bytes: u64,
    /// How long the coordinator waits, in its own clock, for a harvest put in flight when the
    /// node died.
    pub(crate) harvest_grace: Secs,
    /// The reserved key prefix the journal copies live under; relative, ends in `/`.
    pub(crate) journal_prefix: String,
    /// A requirement on the destination's lifecycle, not enforced by the node.
    pub(crate) journal_retention: Secs,
    /// What the store's `init` requires and this design does not judge.
    pub(crate) store_seed: StoreSeed,
    /// The envspecs a placement may adopt, by name.
    pub(crate) envspecs: BTreeMap<String, EnvSpec>,
}

impl PlacementPolicy {
    /// The design's proposed numbers, used by the fake. Not measurements.
    pub(crate) fn proposal() -> Self {
        let mut envspecs = BTreeMap::new();
        envspecs.insert(
            "monorepo-checkout".to_owned(),
            EnvSpec {
                checkout_root: "/work/checkout".to_owned(),
                repo: "internal-monorepo".to_owned(),
                base: "base0000".to_owned(),
            },
        );
        Self {
            lane_lease: 24 * 3600,
            quiesce: 5 * 60,
            export: 20 * 60,
            delete: 10 * 60,
            verify: 5 * 60,
            skew_residual: 60,
            skew_step: 3 * 60,
            begin_wait: 3 * 60,
            warn_lead: 30 * 60,
            min_useful: 60 * 60,
            poll_interval: 60,
            stop_wait: 180,
            sweep_after: 15 * 60,
            doubt_budget: 6 * 3600,
            age_limit: 2 * 3600,
            contract_headroom_bytes: 64 * MIB,
            harvest: 60,
            haircut: None,
            min_export_window: 60,
            export_calls_per_window: 3,
            export_attempt_detail: 8,
            stranded_retry: 3600,
            spent_ask_after: 3,
            refusal_ask_after: 6,
            salvage_retention: 30 * 24 * 3600,
            export_store_bytes: 64 * MIB,
            harvest_grace: 5 * 60,
            journal_prefix: "journal/".to_owned(),
            journal_retention: 90 * 24 * 3600,
            store_seed: StoreSeed::proposal(),
            envspecs,
        }
    }

    /// The least skew a margin may carry: residual uncertainty, the clock-step allowance and one
    /// poll interval, because a periodic timer may fire that late (design section 7).
    pub(crate) fn skew_floor(&self) -> Secs {
        self.skew_residual + self.skew_step + self.poll_interval
    }

    /// The skew term of the margin.
    pub(crate) fn skew(&self) -> Secs {
        self.skew_floor()
    }

    /// A margin whose skew is below the floor does not pay for the timer's lateness.
    pub(crate) fn check_skew(&self, skew: Secs) -> Result<(), Reason> {
        if skew < self.skew_floor() {
            Err(Reason::MarginExcludesLateness)
        } else {
            Ok(())
        }
    }

    /// The whole harvest margin `M`.
    pub(crate) fn margin(&self) -> Secs {
        self.quiesce + self.export + self.delete + self.verify + self.harvest + self.skew()
    }

    /// The numbers' own consistency, judged before a lease is written (design section 7).
    pub(crate) fn validate(&self, config: &ChannelConfig) -> Result<(), String> {
        self.validate_numbers()?;
        // A Local home has no key space to overlap; it is refused on its own at preflight.
        if let ColdHome::Manifold {
            prefix: objects, ..
        } = &config.cold_home
        {
            let prefix = &self.journal_prefix;
            let journal: Vec<&str> = prefix.trim_end_matches('/').split('/').collect();
            let objects: Vec<&str> = objects.split('/').filter(|s| !s.is_empty()).collect();
            let overlaps = |a: &[&str], b: &[&str]| b.len() >= a.len() && b[..a.len()] == *a;
            if overlaps(&journal, &objects) || overlaps(&objects, &journal) {
                return Err("journal_prefix overlaps the object key space".to_owned());
            }
        }
        Ok(())
    }

    /// The part of the judgement that needs no channel: what the node's reaper checks in the
    /// policy it finds pinned in the contract before it acts on it.
    pub(crate) fn validate_numbers(&self) -> Result<(), String> {
        // The numbers are signed, so a pinned zero or negative budget is a policy of its own
        // (a `sweep_after` of zero sweeps at once): each must be what its meaning needs.
        let positive = [
            ("lane_lease", self.lane_lease),
            ("quiesce", self.quiesce),
            ("export", self.export),
            ("delete", self.delete),
            ("verify", self.verify),
            ("begin_wait", self.begin_wait),
            ("stop_wait", self.stop_wait),
            ("sweep_after", self.sweep_after),
            ("doubt_budget", self.doubt_budget),
            ("age_limit", self.age_limit),
            ("min_export_window", self.min_export_window),
            ("salvage_retention", self.salvage_retention),
        ];
        if let Some((name, _)) = positive.iter().find(|(_, value)| *value <= 0) {
            return Err(format!("{name} must be positive"));
        }
        let not_negative = [
            ("skew_residual", self.skew_residual),
            ("skew_step", self.skew_step),
            ("warn_lead", self.warn_lead),
            ("min_useful", self.min_useful),
            ("haircut", self.haircut.unwrap_or(0)),
        ];
        if let Some((name, _)) = not_negative.iter().find(|(_, value)| *value < 0) {
            return Err(format!("{name} must not be negative"));
        }
        if self.min_export_window >= self.export {
            return Err("min_export_window must be below the export budget".to_owned());
        }
        if self.export_calls_per_window < 1
            || self.export_attempt_detail < 1
            || self.refusal_ask_after < 1
            || self.spent_ask_after < 1
        {
            return Err("export_calls_per_window, export_attempt_detail, refusal_ask_after and spent_ask_after must be at least 1".to_owned());
        }
        if self.stranded_retry < self.poll_interval {
            return Err("stranded_retry must not be below poll_interval".to_owned());
        }
        if self.harvest <= 0 || self.harvest_grace <= 0 || self.journal_retention <= 0 {
            return Err("harvest, harvest_grace and journal_retention must be positive".to_owned());
        }
        let prefix = &self.journal_prefix;
        if prefix.is_empty()
            || prefix.starts_with('/')
            || prefix.split('/').any(|segment| segment == "..")
            || !prefix.ends_with('/')
        {
            return Err("journal_prefix must be relative, free of `..` and end in `/`".to_owned());
        }
        if self.poll_interval <= 0 {
            return Err("poll_interval must be positive".to_owned());
        }
        Ok(())
    }

    /// The digest the row records, so a changed policy never silently re-reads an old lease.
    pub(crate) fn digest(&self) -> String {
        // BTreeMap keeps the serialization canonical.
        let bytes = serde_json::to_vec(self).expect("a policy serializes");
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
