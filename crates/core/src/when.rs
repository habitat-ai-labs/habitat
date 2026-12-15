//! Times given by people or agents: `2026-12-05T08:00:00Z`, `2026-12-05`,
//! or a duration from now such as `30m`, `2h`, `3d` or `1w`.

use crate::CoreError;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, Duration, OffsetDateTime};

/// Parses `input` as an absolute time (RFC 3339 or a date, taken as
/// midnight UTC) or as a duration from `now`.
pub fn parse(input: &str, now: OffsetDateTime) -> Result<OffsetDateTime, CoreError> {
    let input = input.trim();
    if let Ok(at) = OffsetDateTime::parse(input, &Rfc3339) {
        return Ok(at);
    }
    if let Ok(date) = Date::parse(input, format_description!("[year]-[month]-[day]")) {
        return Ok(date.midnight().assume_utc());
    }
    let digits = input.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &input[digits.len()..];
    let amount: i64 = digits.trim().parse().map_err(|_| invalid(input))?;
    if amount <= 0 {
        return Err(invalid(input));
    }
    let duration = match unit {
        "s" => Duration::seconds(amount),
        "m" | "min" => Duration::minutes(amount),
        "h" => Duration::hours(amount),
        "d" => Duration::days(amount),
        "w" => Duration::weeks(amount),
        _ => return Err(invalid(input)),
    };
    Ok(now + duration)
}

/// Formats a time as RFC 3339 in UTC, to the second.
pub fn format(at: OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .unwrap_or(at)
        .format(&Rfc3339)
        .unwrap_or_else(|_| String::from("1970-01-01T00:00:00Z"))
}

/// The time `seconds` from now, formatted.
pub fn in_seconds(seconds: u64) -> String {
    format(now() + time::Duration::seconds(i64::try_from(seconds).unwrap_or(i64::MAX / 2)))
}

/// The current time in UTC.
pub fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

/// True if `at` (RFC 3339) is now or in the past. An unreadable time counts
/// as past, so a damaged wake time never keeps an agent asleep forever.
pub fn has_passed(at: &str) -> bool {
    OffsetDateTime::parse(at, &Rfc3339).map_or(true, |t| t <= now())
}

/// When a lifetime of `days` that started at `since` (RFC 3339) ends.
pub fn lifetime_end(since: &str, days: u32) -> Option<OffsetDateTime> {
    let start = OffsetDateTime::parse(since, &Rfc3339).ok()?;
    Some(start + time::Duration::days(i64::from(days)))
}

/// Whether a lifetime of `days` that started at `since` is over at `at`.
/// An unreadable start never ends a lifetime: retiring is not undone lightly.
pub fn lifetime_over(since: &str, days: u32, at: OffsetDateTime) -> bool {
    lifetime_end(since, days).is_some_and(|end| end <= at)
}

fn invalid(input: &str) -> CoreError {
    CoreError::Corrupt(format!(
        "`{input}` is not a time: use 2026-12-05T08:00:00Z, 2026-12-05, or a duration such as 30m, 2h, 3d, 1w"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifetimes_end_after_their_days() {
        let at = OffsetDateTime::parse("2026-12-10T00:00:00Z", &Rfc3339).unwrap();
        assert!(lifetime_over("2026-12-01T00:00:00Z", 9, at));
        assert!(!lifetime_over("2026-12-01T00:00:00Z", 10, at));
        assert!(!lifetime_over("not a time", 0, at));
    }
    use time::macros::datetime;

    #[test]
    fn times_and_durations_are_understood() {
        let now = datetime!(2026-12-04 06:00 UTC);
        assert_eq!(parse("2h", now).unwrap(), datetime!(2026-12-04 08:00 UTC));
        assert_eq!(parse("3d", now).unwrap(), datetime!(2026-12-07 06:00 UTC));
        assert_eq!(parse("1w", now).unwrap(), datetime!(2026-12-11 06:00 UTC));
        assert_eq!(
            parse("2026-12-05", now).unwrap(),
            datetime!(2026-12-05 00:00 UTC)
        );
        assert_eq!(
            parse("2026-12-05T08:30:00-06:00", now).unwrap(),
            datetime!(2026-12-05 14:30 UTC)
        );
        for bad in ["soon", "0h", "-2h", "2y", ""] {
            assert!(parse(bad, now).is_err(), "{bad}");
        }
        assert_eq!(
            format(datetime!(2026-12-05 14:30:12.5 UTC)),
            "2026-12-05T14:30:12Z"
        );
        assert!(has_passed("2020-01-01T00:00:00Z"));
        assert!(!has_passed("2999-01-01T00:00:00Z"));
    }
}
