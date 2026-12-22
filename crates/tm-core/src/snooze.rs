//! Snoozes: how long an Issue is out of the ready queue.

use std::fmt;

/// The built-in field that holds an Issue's snooze.
pub const FIELD: &str = "snooze";

const ACTIVITY: &str = "activity";

/// When a snooze ends, read against the clock and the Issue rather than
/// written when it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snooze {
    /// At this UTC time.
    Until(i64),
    /// At the next comment or change to the Issue.
    Activity,
}

impl Snooze {
    /// Reads a stored value: an RFC 3339 time, or `activity`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text == ACTIVITY {
            return Some(Self::Activity);
        }
        text.parse::<jiff::Timestamp>()
            .ok()
            .map(|at| Self::Until(at.as_millisecond()))
    }

    /// Whether it still holds at `now_ms`, given whether the Issue had any
    /// `activity` since it was set.
    #[must_use]
    pub const fn holds(self, now_ms: i64, activity: bool) -> bool {
        match self {
            Self::Until(until_ms) => now_ms < until_ms,
            Self::Activity => !activity,
        }
    }
}

/// As [`Snooze::parse`] reads it.
impl fmt::Display for Snooze {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Activity => f.write_str(ACTIVITY),
            Self::Until(ms) => match jiff::Timestamp::from_millisecond(*ms) {
                Ok(at) => write!(f, "{at}"),
                Err(_) => write!(f, "{ms}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snooze_reads_back_as_written() {
        for snooze in [Snooze::Until(1_800_000_000_123), Snooze::Activity] {
            assert_eq!(Snooze::parse(&snooze.to_string()), Some(snooze));
        }
        assert_eq!(Snooze::parse("soon"), None);
    }

    #[test]
    fn a_time_ends_by_the_clock_and_activity_by_a_later_change() {
        let until = Snooze::Until(100);
        assert!(until.holds(99, true));
        assert!(!until.holds(100, false));
        assert!(Snooze::Activity.holds(i64::MAX, false));
        assert!(!Snooze::Activity.holds(0, true));
    }
}
