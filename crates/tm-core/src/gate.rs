//! Gates: what an Issue waits on outside tm (ADR 0023).

use serde::{Deserialize, Serialize};

/// The field a Gate's lift is filed under, one element per Gate.
pub const FIELD: &str = "gates";

/// What a Gate waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Gate {
    /// Holds the Issue back until this UTC time, read against the clock.
    Timer { until_ms: i64 },
    /// Holds the Issue back on a question `of` answers (`tm ask`), until
    /// it is answered or withdrawn; its projection is `waiting_on`.
    Human { of: String },
}

impl Gate {
    /// Whether it still holds its Issue back at `now_ms`, unless lifted.
    #[must_use]
    pub const fn holds_at(&self, now_ms: i64) -> bool {
        match self {
            Self::Timer { until_ms } => now_ms < *until_ms,
            Self::Human { .. } => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_holds_until_its_time_and_a_question_until_lifted() {
        let timer = Gate::Timer { until_ms: 100 };
        assert!(timer.holds_at(99));
        assert!(!timer.holds_at(100));
        assert!(Gate::Human { of: "kim".into() }.holds_at(i64::MAX));
    }

    #[test]
    fn a_gate_is_written_with_its_type() {
        let json = serde_json::to_string(&Gate::Timer { until_ms: 5 }).unwrap();
        assert_eq!(json, r#"{"type":"timer","until_ms":5}"#);
        let json = serde_json::to_string(&Gate::Human { of: "kim".into() }).unwrap();
        assert_eq!(json, r#"{"type":"human","of":"kim"}"#);
    }
}
