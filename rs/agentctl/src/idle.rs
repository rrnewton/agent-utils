//! Deterministic agent idle measurement (#2990 agentctl-idle-measurement).
//!
//! Idle time comes only from a harness-recorded turn end. Creation time, last
//! output, file modification time, and screen stillness never fabricate one.

use serde::Serialize;
use serde_json::{json, Value};

use crate::harness::transcript::{Activity, TurnEnd};

/// Current measurement plus turn ends visible in the bounded source.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Measurement {
    /// Newest turn end, Unix seconds.
    pub last_turn_end_at: Option<f64>,
    /// Its outcome.
    pub last_turn_end_outcome: Option<String>,
    /// Seconds idle at the injected clock, only when provably idle.
    pub idle_seconds: Option<f64>,
    /// `transcript`, `headless-events`, or `unknown` when no turn end is known.
    pub idle_source: Option<String>,
    /// Visible ends, oldest first.
    #[serde(skip)]
    pub ends: Vec<TurnEnd>,
}

impl Default for Measurement {
    fn default() -> Self {
        Self {
            last_turn_end_at: None,
            last_turn_end_outcome: None,
            idle_seconds: None,
            idle_source: Some("unknown".to_owned()),
            ends: Vec::new(),
        }
    }
}

impl Measurement {
    /// Measure `ends` at `now`. `open` means a turn, request, or foreground
    /// tool is open; recorded end fields remain, but idle is null.
    #[must_use]
    pub fn measure(now: f64, status: &str, ends: Vec<TurnEnd>, open: bool, source: &str) -> Self {
        let Some(last) = ends.last().cloned() else {
            return Self::default();
        };
        let idle = (!open && matches!(status, "idle" | "done")).then(|| (now - last.at).max(0.0));
        Self {
            last_turn_end_at: Some(last.at),
            last_turn_end_outcome: Some(last.outcome),
            idle_seconds: idle,
            idle_source: Some(source.to_owned()),
            ends,
        }
    }

    /// Measure transcript activity; absent/error/no-end activity is explicit nulls.
    #[must_use]
    pub fn from_activity(now: f64, status: &str, activity: Option<&Activity>) -> Self {
        let Some(activity) = activity.filter(|a| a.error.is_none()) else {
            return Self::default();
        };
        Self::measure(
            now,
            status,
            activity.turn_ends.clone(),
            activity.turn_open || activity.request_since.is_some() || activity.tool.is_some(),
            "transcript",
        )
    }

    /// Write the four row fields, nulls included.
    pub fn apply_to(&self, row: &mut Value) {
        row["last_turn_end_at"] = json!(self.last_turn_end_at);
        row["last_turn_end_outcome"] = json!(self.last_turn_end_outcome);
        row["idle_seconds"] = json!(self.idle_seconds);
        row["idle_source"] = json!(self.idle_source);
    }
}

/// Escalation levels due for an idle age: configured threshold, 4h, 12h, red 24h.
/// Returns the highest due level number (0..=3), if any.
#[must_use]
pub fn due_level(age_seconds: f64, threshold_seconds: f64) -> Option<u8> {
    if age_seconds < threshold_seconds {
        None
    } else if age_seconds > 24.0 * 3600.0 {
        Some(3)
    } else if age_seconds >= 12.0 * 3600.0 {
        Some(2)
    } else if age_seconds >= 4.0 * 3600.0 {
        Some(1)
    } else {
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn end(at: f64) -> TurnEnd {
        TurnEnd {
            at,
            outcome: "completed".into(),
        }
    }
    #[test]
    fn injected_clock_and_open_or_working_nulls() {
        let m = Measurement::measure(1_000.0, "idle", vec![end(400.0)], false, "transcript");
        assert_eq!(m.idle_seconds, Some(600.0));
        assert_eq!(
            Measurement::measure(1_000.0, "working", vec![end(400.0)], false, "transcript")
                .idle_seconds,
            None
        );
        assert_eq!(
            Measurement::measure(1_000.0, "idle", vec![end(400.0)], true, "transcript")
                .idle_seconds,
            None
        );
        assert_eq!(Measurement::default().last_turn_end_at, None);
        // Future end (clock skew) clamps, never negative.
        assert_eq!(
            Measurement::measure(100.0, "done", vec![end(400.0)], false, "transcript").idle_seconds,
            Some(0.0)
        );
    }
    #[test]
    fn escalation_boundaries() {
        assert_eq!(due_level(599.0, 600.0), None);
        assert_eq!(due_level(600.0, 600.0), Some(0));
        assert_eq!(due_level(4.0 * 3600.0, 600.0), Some(1));
        assert_eq!(due_level(12.0 * 3600.0, 600.0), Some(2));
        assert_eq!(due_level(24.0 * 3600.0, 600.0), Some(2));
        assert_eq!(due_level(24.0 * 3600.0 + 1.0, 600.0), Some(3));
    }
}
