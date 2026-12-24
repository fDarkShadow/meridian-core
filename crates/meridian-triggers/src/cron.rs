// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use croner::parser::{CronParser, Seconds};
use jiff::tz::TimeZone;
use jiff::Timestamp;
use time::OffsetDateTime;

use crate::{Result, TriggerError};

/// The first window of the schedule after `after`.
pub(crate) fn next(cron: &str, timezone: &str, after: OffsetDateTime) -> Result<OffsetDateTime> {
    let invalid = |e: &dyn std::fmt::Display| TriggerError::Invalid(format!("`{cron}`: {e}"));
    let zone = TimeZone::get(timezone)
        .map_err(|_| TriggerError::Invalid(format!("unknown time zone `{timezone}`")))?;
    let schedule = CronParser::builder()
        .seconds(Seconds::Disallowed)
        .build()
        .parse(cron)
        .map_err(|e| invalid(&e))?;
    let after = Timestamp::from_second(after.unix_timestamp()).map_err(|e| invalid(&e))?;
    let next = schedule
        .find_next_occurrence(&after.to_zoned_datetime(zone), false)
        .map_err(|e| invalid(&e))?;
    OffsetDateTime::from_unix_timestamp(next.timestamp().as_second()).map_err(|e| invalid(&e))
}

#[cfg(test)]
mod tests {
    use time::format_description::well_known::Rfc3339;

    use super::*;

    fn after(cron: &str, zone: &str, from: &str) -> String {
        let from = OffsetDateTime::parse(from, &Rfc3339).unwrap();
        next(cron, zone, from).unwrap().format(&Rfc3339).unwrap()
    }

    #[test]
    fn a_window_follows_the_clock_of_its_time_zone() {
        let daily = "0 9 * * *";
        assert_eq!(after(daily, "UTC", "2026-01-01T09:00:00Z"), "2026-01-02T09:00:00Z");
        assert_eq!(after(daily, "Europe/Paris", "2026-01-01T12:00:00Z"), "2026-01-02T08:00:00Z");
        assert_eq!(after(daily, "Europe/Paris", "2026-07-01T12:00:00Z"), "2026-07-02T07:00:00Z");
    }

    #[test]
    fn an_hour_that_does_not_exist_or_exists_twice_fires_once() {
        let night = "30 2 * * *";
        let spring = after(night, "Europe/Paris", "2026-03-28T12:00:00Z");
        assert!(spring.starts_with("2026-03-29T01"), "{spring}");
        let autumn = after(night, "Europe/Paris", "2026-10-24T12:00:00Z");
        let following = after(night, "Europe/Paris", &autumn);
        assert!(autumn.starts_with("2026-10-25") && following.starts_with("2026-10-26"));
    }

    #[test]
    fn bad_schedules_are_refused() {
        for (cron, zone) in [
            ("* * * * * *", "UTC"),
            ("61 * * * *", "UTC"),
            ("", "UTC"),
            ("0 0 30 2 *", "UTC"),
            ("0 9 * * *", "Mars/Base"),
        ] {
            assert!(next(cron, zone, OffsetDateTime::UNIX_EPOCH).is_err(), "{cron} {zone}");
        }
    }
}
