//! `--until WHEN`, as `tm gate` and `tm defer` read it.

use crate::error::CliError;

/// `when` as UTC milliseconds: a duration from `now_ms`, a date's start in
/// local time, or an RFC 3339 time. One already past is refused, since it
/// would hold nothing back.
pub(crate) fn until_ms(when: &str, now_ms: i64) -> Result<i64, CliError> {
    let refused = |reason: &str| {
        CliError::new("invalid_value", format!("--until {when:?} {reason}"))
            .with("field", "until")
            .with("reason", reason)
    };
    let at = if let Some(ms) = tm_core::duration::parse_ms(when) {
        i64::try_from(ms)
            .ok()
            .and_then(|ms| now_ms.checked_add(ms))
            .ok_or_else(|| refused("is too far ahead"))?
    } else if tm_core::scheme::is_date(when) {
        let date: jiff::civil::Date = when.parse().map_err(|_| refused("is no date"))?;
        date.at(0, 0, 0, 0)
            .to_zoned_datetime(
                jiff::tz::TimeZone::try_system()
                    .map_err(|_| refused("needs a readable local time zone; set TZ"))?,
            )
            .map_err(|_| refused("has no start in the local time zone"))?
            .timestamp()
            .as_millisecond()
    } else {
        when.parse::<jiff::Timestamp>()
            .map_err(|_| {
                refused("is not a duration such as 3d, a date YYYY-MM-DD or an RFC 3339 time")
            })?
            .as_millisecond()
    };
    if at <= now_ms {
        return Err(refused("is already past"));
    }
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_reads_a_duration_a_date_and_a_time() {
        let now = jiff::Timestamp::from_second(1_800_000_000)
            .unwrap()
            .as_millisecond();
        assert_eq!(until_ms("2h", now).unwrap(), now + 7_200_000);
        assert_eq!(
            until_ms("2027-01-15T12:00:00Z", now).unwrap(),
            "2027-01-15T12:00:00Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_millisecond()
        );
        assert!(until_ms("2027-02-01", now).is_ok());
        for bad in ["0m", "2020-01-01", "soon"] {
            assert!(until_ms(bad, now).is_err(), "{bad}");
        }
    }
}
