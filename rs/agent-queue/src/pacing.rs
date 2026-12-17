//! Message pacing tiers (#3131). Owner directives never wait.
use serde::{Deserialize, Serialize};
/// How urgently a queued message may interrupt its recipient.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Non-actionable status: one coalesced digest, idle only.
    Status,
    /// Ordinary update, spaced by the watcher drain.
    #[default]
    Update,
    /// Time-sensitive blocker with a reason.
    Blocker,
    /// Owner directive, never delayed by pacing.
    Owner,
}
impl Tier {
    /// Minimum recipient spacing.
    pub fn spacing_seconds(self) -> f64 {
        match self {
            Self::Status => 60.0,
            Self::Update => 45.0,
            Self::Blocker => 15.0,
            Self::Owner => 0.0,
        }
    }
    /// Minimum sender cooldown.
    pub fn cooldown_seconds(self) -> f64 {
        match self {
            Self::Status => 0.0,
            Self::Update => 30.0,
            Self::Blocker => 15.0,
            Self::Owner => 0.0,
        }
    }
    /// Whether pacing allows delivery now.
    pub fn due(self, last_delivery: Option<f64>, last_sender: Option<f64>, now: f64) -> bool {
        self == Self::Owner
            || (last_delivery.is_none_or(|t| now - t >= self.spacing_seconds())
                && last_sender.is_none_or(|t| now - t >= self.cooldown_seconds()))
    }
    /// Rank below the owner, higher first.
    pub fn rank(self) -> u8 {
        match self {
            Self::Owner => 3,
            Self::Blocker => 2,
            Self::Update => 1,
            Self::Status => 0,
        }
    }
    /// Hourly owner budget; chat-bound coordinators get the largest.
    pub fn tier3_budget(chat_bound: bool, height: u32) -> u32 {
        if chat_bound {
            24
        } else if height == 0 {
            12
        } else {
            4
        }
    }
}
/// Registry pacing policy (#3131): tier0's quiet bound and the
/// anti-starvation deadlines below absolute tier3. Deadlines are the
/// wall-time form of the headless wrapper's fairness backstop: aged
/// work beats fresh blockers, and an outage backlog orders by
/// weighted age rather than starving its low tiers forever.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    /// Whether tier0 is separate; off keeps status in ordinary digests.
    pub tier0: bool,
    /// Seconds since the recipient's last inbound before tier0 may go.
    pub tier0_quiet_seconds: u64,
    /// Tier0 deadline and starvation cap, seconds owed.
    pub tier0_deadline_seconds: u64,
    /// Tier1 deadline, seconds queued.
    pub tier1_deadline_seconds: u64,
    /// Tier2 deadline, seconds queued.
    pub tier2_deadline_seconds: u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            tier0: true,
            tier0_quiet_seconds: 60,
            tier0_deadline_seconds: 1800,
            tier1_deadline_seconds: 600,
            tier2_deadline_seconds: 120,
        }
    }
}
impl Policy {
    /// When `tier` queued or owed since `since` reaches its deadline.
    pub fn deadline(self, tier: Tier, since: f64) -> f64 {
        since
            + match tier {
                Tier::Status => self.tier0_deadline_seconds,
                Tier::Update => self.tier1_deadline_seconds,
                Tier::Blocker => self.tier2_deadline_seconds,
                Tier::Owner => 0,
            } as f64
    }
    /// Which tier0 gate opened, if one did: the recipient must be
    /// idle or done either way. `cap` waives only the quiet bound.
    pub fn tier0_gate(
        self,
        idle: bool,
        last_inbound: Option<f64>,
        owed_since: f64,
        now: f64,
    ) -> Option<&'static str> {
        if !self.tier0 || !idle {
            return None;
        }
        if now >= self.deadline(Tier::Status, owed_since) {
            return Some("cap");
        }
        last_inbound
            .is_none_or(|t| now - t >= self.tier0_quiet_seconds as f64)
            .then_some("quiet")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_never_waits() {
        assert!(Tier::Owner.due(Some(100.0), Some(100.0), 100.0));
        assert!(!Tier::Update.due(Some(100.0), None, 144.0));
        assert!(Tier::Update.due(Some(100.0), None, 145.0));
        assert_eq!(Tier::tier3_budget(true, 3), 24);
        assert_eq!(Tier::tier3_budget(false, 0), 12);
        assert!(!Tier::Blocker.due(Some(100.0), None, 114.0));
    }
    #[test]
    fn deadlines_let_aged_work_beat_fresh_blockers() {
        let policy = Policy::default();
        // Nine-minute tier1 and 29-minute tier0 both precede fresh tier2.
        assert!(policy.deadline(Tier::Update, 0.0) < policy.deadline(Tier::Blocker, 540.0));
        assert!(policy.deadline(Tier::Status, 0.0) < policy.deadline(Tier::Blocker, 1740.0));
        assert_eq!(policy.tier0_gate(false, None, 0.0, 9999.0), None);
        assert_eq!(policy.tier0_gate(true, Some(100.0), 0.0, 159.0), None);
        assert_eq!(
            policy.tier0_gate(true, Some(100.0), 0.0, 160.0),
            Some("quiet")
        );
        assert_eq!(
            policy.tier0_gate(true, Some(1799.0), 0.0, 1800.0),
            Some("cap")
        );
    }
}
