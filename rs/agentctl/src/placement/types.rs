//! Shared vocabulary: steps, refusal reasons and the refusal record.

use serde::{Deserialize, Serialize};
use std::fmt;

/// An instant in one clock domain, in whole seconds. The coordinator and the node each have
/// their own domain (design section 7), so a value is only meaningful beside its clock.
pub(crate) type Secs = i64;

/// A step of establishing or tearing down a placed lane, in the order the design runs them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub(crate) enum Step {
    /// Pure judgement from capabilities and policy, before anything is written or reserved.
    Preflight,
    /// The intent row, durable before the backend is called.
    Intent,
    /// The promptless session and node.
    Reserve,
    /// A machine, proven.
    Ready,
    /// The pinned build.
    PinBuild,
    /// The egress plan's promise, checked on the node.
    Probe,
    /// Declaration, lease, manifest, node row and credential.
    WriteContract,
    /// The node timer.
    StartReaper,
    /// The slot, adopted or created.
    CreateSlot,
    /// The harness's working directory and cgroup.
    Bind,
    /// The delivery plan.
    DeliverBrief,
    /// Freeze the lane and verify its holders.
    Quiesce,
    /// Outputs, including the rescue.
    Export,
    /// The lane roots.
    Delete,
    /// Zero bytes under the lane roots.
    Verify,
    /// Positive evidence the reservation is gone.
    ConfirmGone,
}

/// Why a step refused. A closed set, so tests match on the reason and not on wording.
/// Admission-type refusals keep the admission design's names.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) enum Reason {
    /// The platform refused the caller.
    IdentityDenied,
    /// The platform's cap on reservations was reached.
    OverCap,
    /// The backend reports no expiry at all.
    PlatformExpiryUnreported,
    /// The backend reports only a not-later-than ceiling and policy allows no haircut.
    PlatformExpiryNotGuaranteed,
    /// The lease granted leaves no useful lane time after the harvest margin.
    LeaseTooShort,
    /// A session exists but no machine does yet.
    NotReady,
    /// The node runs a different build than the pin.
    BuildMismatch,
    /// A public repo with no egress the policy accepts.
    PublicRepoNoEgress,
    /// The node cannot produce what the egress plan promised.
    EgressPlanWrong,
    /// No cgroup fence for the lane.
    NoFence,
    /// No narrow per-incarnation outputs credential can be minted.
    NoNodeCredential,
    /// The pinned outputs channel has no operation listing.
    OutputsListingMissing,
    /// Exported objects would stay on the node.
    OutputsDestinationOnNode,
    /// No separate create-only harvest credential can be minted for the journal prefix.
    JournalHarvestMissing,
    /// A declaration whose static shape or geometry is wrong.
    DeclarationInvalid,
    /// The policy's own numbers are inconsistent.
    PolicyInvalid,
    /// No bounded pool for the contract allocation.
    NoContractHeadroom,
    /// The node scheduler does not survive a reboot.
    ReaperNotPersistent,
    /// The node timer did not arm, or fires too slowly for its inbox.
    ReaperAbsent,
    /// The harness is not running in the slot root.
    NotBound,
    /// The intent row could not be made durable.
    RowWriteFailed,
    /// A node file did not write or read back.
    NodeWriteFailed,
    /// An input of the delivery plan did not land.
    DeliveryFailed,
    /// The admission design's refusal: the request would cross proven backing.
    ReservationBudgetExceeded,
    /// The admission design's pause-by-doubt: evidence is missing, so nothing is claimed.
    PauseByDoubt,
    /// The export carried no rescue and no proof that none was needed.
    RescueMissing,
    /// A writer outside the lane cgroup holds a file under the slot root.
    EscapedWriter,
    /// A renewal would run past the platform's guaranteed time.
    RenewalBeyondPlatform,
    /// A renewal arrived after teardown began.
    RenewalAfterTeardown,
    /// The lease after a renewal would leave too little useful time.
    RenewalTooLate,
    /// A margin whose skew term does not include the timer's lateness.
    MarginExcludesLateness,
    /// A begin request the reaper did not acknowledge in time: no input was sent.
    BeginUnacknowledged,
    /// The node swept the incarnation before the verb or request arrived.
    Swept,
    /// The node refused the incarnation (an unwind) before the verb or request arrived.
    Refused,
    /// A teardown had started, or expiry was due, when a `begin` arrived.
    TeardownDue,
    /// The coordinator died at a crash point inside a verb (test machinery).
    Crashed,
    /// A halt before the export finished, which the contract forbids.
    HaltBeforeExport,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Reason::ReservationBudgetExceeded => "reservation-budget-exceeded",
            Reason::PauseByDoubt => "pause-by-doubt",
            other => return write!(f, "{other:?}"),
        };
        f.write_str(name)
    }
}

/// A refusal always names the step, so a user reads where the contract broke.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Refusal {
    /// The step that refused.
    pub(crate) step: Step,
    /// The closed reason.
    pub(crate) reason: Reason,
    /// Human detail: arithmetic, evidence, what was left behind.
    pub(crate) detail: String,
}

impl Refusal {
    /// Build a refusal.
    pub(crate) fn new(step: Step, reason: Reason, detail: impl Into<String>) -> Self {
        Self {
            step,
            reason,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "refused at {:?}: {}: {}",
            self.step, self.reason, self.detail
        )
    }
}
