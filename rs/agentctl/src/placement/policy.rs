//! The numbers a placement uses. Every one lives here; the design's budgets, lease and windows
//! are proposals, unmeasured, and a test may hard-code one only in the worked-example test.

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
    /// When set, a not-later-than expiry is accepted with this much taken off.
    pub(crate) haircut: Option<Secs>,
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
            haircut: None,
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
        self.quiesce + self.export + self.delete + self.verify + self.skew()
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
