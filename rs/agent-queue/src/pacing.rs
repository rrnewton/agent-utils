//! Message pacing tiers (#3131). Owner directives never wait.
use serde::{Deserialize, Serialize};
/// How urgently a queued message may interrupt its recipient.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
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
            Self::Update => 45.0,
            Self::Blocker => 15.0,
            Self::Owner => 0.0,
        }
    }
    /// Minimum sender cooldown.
    pub fn cooldown_seconds(self) -> f64 {
        match self {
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
/// Body-free pacing aggregate.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Telemetry {
    /// Sender name.
    pub sender: String,
    /// Recipient name.
    pub recipient: String,
    /// Message tier.
    pub tier: Tier,
    /// Queued count.
    pub queued: u64,
    /// Delivered count.
    pub delivered: u64,
    /// Delayed count.
    pub delayed: u64,
    /// Coalesced count.
    pub coalesced: u64,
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
}
