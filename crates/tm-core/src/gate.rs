//! Gates: what an Issue waits on outside tm (ADR 0023).

use serde::{Deserialize, Serialize};

/// The field a Gate's lift is filed under, one element per Gate.
pub const FIELD: &str = "gates";

/// What a Gate waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Gate {
    /// Holds the Issue back until this UTC time, read against the clock.
    Timer { until_ms: i64 },
}

impl Gate {
    /// Whether it still holds its Issue back at `now_ms`, unless lifted.
    #[must_use]
    pub const fn holds_at(&self, now_ms: i64) -> bool {
        match self {
            Self::Timer { until_ms } => now_ms < *until_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_holds_until_its_time() {
        let timer = Gate::Timer { until_ms: 100 };
        assert!(timer.holds_at(99));
        assert!(!timer.holds_at(100));
    }

    #[test]
    fn a_gate_is_written_with_its_type() {
        let json = serde_json::to_string(&Gate::Timer { until_ms: 5 }).unwrap();
        assert_eq!(json, r#"{"type":"timer","until_ms":5}"#);
    }
}
