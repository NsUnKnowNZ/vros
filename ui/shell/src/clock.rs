//! The clock (docs/plans/M17.md §3): the wall clock (seconds since 1970,
//! UTC) plus a fixed offset is local time. No time zone database and no
//! summer time: the offset is a setting (`vros clock offset +02:00`).

use alloc::format;
use alloc::string::String;

/// A local date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    /// 0 is Monday.
    pub weekday: u32,
}

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

impl Civil {
    /// Local time `offset_min` minutes east of UTC at `unix_secs`.
    pub fn new(unix_secs: i64, offset_min: i32) -> Self {
        let secs = unix_secs + i64::from(offset_min) * 60;
        let days = secs.div_euclid(86_400);
        let of_day = secs.rem_euclid(86_400) as u32;
        // Days to a date (Howard Hinnant's `civil_from_days`).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Civil {
            year,
            month,
            day,
            hour: of_day / 3600,
            minute: of_day % 3600 / 60,
            // 1970-01-01 was a Thursday.
            weekday: (days + 3).rem_euclid(7) as u32,
        }
    }

    /// `14:05`.
    pub fn time(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    /// `Thu 10 Dec`.
    pub fn date(&self) -> String {
        format!(
            "{} {} {}",
            DAYS[self.weekday as usize % 7],
            self.day,
            MONTHS[(self.month as usize + 11) % 12]
        )
    }

    /// `14:05  Thu 10 Dec`, as the spine shows it.
    pub fn line(&self) -> String {
        format!("{}  {}", self.time(), self.date())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_become_local_dates() {
        // 2026-12-10 12:05:30 UTC.
        let t = 1_796_904_330;
        let c = Civil::new(t, 120);
        assert_eq!(
            (c.year, c.month, c.day, c.hour, c.minute),
            (2026, 12, 10, 14, 5)
        );
        assert_eq!(c.line(), "14:05  Thu 10 Dec");
        // The offset carries over midnight, a month's end and a leap day.
        assert_eq!(Civil::new(t, 12 * 60).line(), "00:05  Fri 11 Dec");
        assert_eq!(Civil::new(0, 0).line(), "00:00  Thu 1 Jan");
        assert_eq!(Civil::new(-60, 0).line(), "23:59  Wed 31 Dec");
        // 2028-02-29 23:30 UTC, then half an hour east.
        let leap = 1_835_479_800;
        assert_eq!(Civil::new(leap, 0).line(), "23:30  Tue 29 Feb");
        assert_eq!(Civil::new(leap, 30).line(), "00:00  Wed 1 Mar");
    }
}
