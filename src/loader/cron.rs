//! Times of `M.at`: `09:30`, days with a time (`mon 09:00`, `mon-fri 09:00`, `sat,sun 10:30`,
//! `weekdays 08:00`), or a five-field cron expression (`0 9 * * 1-5`).

/// A set of minutes, hours, days of the month, months, and weekdays (0 is Sunday).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    any_day: bool,
    any_weekday: bool,
}

const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// Parses one cron field into a bit set of values between `low` and `high`.
fn field(text: &str, low: u32, high: u32, names: &[&str]) -> Option<u64> {
    let value = |text: &str| -> Option<u32> {
        let text = text.to_ascii_lowercase();
        if let Some(index) = names.iter().position(|name| *name == text) {
            return Some(index as u32 + low);
        }
        let number: u32 = text.parse().ok()?;
        // Cron allows 7 for Sunday too.
        if names.len() == 7 && number == 7 {
            return Some(0);
        }
        Some(number)
    };
    let mut bits = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (low, high)
        } else if let Some((a, b)) = range.split_once('-') {
            (value(a)?, value(b)?)
        } else {
            let single = value(range)?;
            (single, if step > 1 { high } else { single })
        };
        if from < low || to > high || from > to {
            return None;
        }
        let mut current = from;
        while current <= to {
            bits |= 1 << current;
            current += step;
        }
    }
    (bits != 0).then_some(bits)
}

fn days_word(text: &str) -> Option<&'static str> {
    match text {
        "daily" | "everyday" => Some("*"),
        "weekdays" => Some("mon-fri"),
        "weekends" => Some("sat,sun"),
        _ => None,
    }
}

impl Cron {
    pub fn parse(text: &str) -> Option<Self> {
        let parts = text.split_whitespace().collect::<Vec<_>>();
        match parts.as_slice() {
            [time] => Self::at(time, "*"),
            [days, time] => {
                let days = days.to_ascii_lowercase();
                Self::at(time, days_word(&days).unwrap_or(&days))
            }
            [minute, hour, day, month, weekday] => Self::fields(minute, hour, day, month, weekday),
            _ => None,
        }
    }

    fn at(time: &str, weekdays: &str) -> Option<Self> {
        let (hours, minutes) = time.split_once(':')?;
        let hours: u32 = hours.parse().ok()?;
        let minutes: u32 = minutes.parse().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        Self::fields(&minutes.to_string(), &hours.to_string(), "*", "*", weekdays)
    }

    fn fields(minute: &str, hour: &str, day: &str, month: &str, weekday: &str) -> Option<Self> {
        Some(Self {
            minutes: field(minute, 0, 59, &[])?,
            hours: field(hour, 0, 23, &[])? as u32,
            days: field(day, 1, 31, &[])? as u32,
            months: field(month, 1, 12, &[])? as u16,
            weekdays: field(weekday, 0, 6, &WEEKDAYS)? as u8,
            any_day: day == "*",
            any_weekday: weekday == "*",
        })
    }

    /// Whether the minute matches. As in cron, when both the day of the month and the weekday
    /// are limited, either one is enough.
    pub fn matches(&self, minute: u32, hour: u32, day: u32, month: u32, weekday: u32) -> bool {
        let day_ok = self.days & (1 << day) != 0;
        let weekday_ok = self.weekdays & (1 << weekday) != 0;
        let date_ok = match (self.any_day, self.any_weekday) {
            (true, true) => true,
            (true, false) => weekday_ok,
            (false, true) => day_ok,
            (false, false) => day_ok || weekday_ok,
        };
        self.minutes & (1 << minute) != 0
            && self.hours & (1 << hour) != 0
            && self.months & (1 << month) != 0
            && date_ok
    }

    /// Matches a local time.
    pub fn matches_time<T: chrono::Datelike + chrono::Timelike>(&self, time: &T) -> bool {
        self.matches(
            time.minute(),
            time.hour(),
            time.day(),
            time.month(),
            time.weekday().num_days_from_sunday(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_times_and_days() {
        let daily = Cron::parse("09:30").unwrap();
        assert!(daily.matches(30, 9, 15, 6, 3));
        assert!(!daily.matches(31, 9, 15, 6, 3));
        let monday = Cron::parse("mon 09:00").unwrap();
        assert!(monday.matches(0, 9, 1, 1, 1));
        assert!(!monday.matches(0, 9, 1, 1, 2));
        let workdays = Cron::parse("Mon-Fri 08:15").unwrap();
        assert!(workdays.matches(15, 8, 1, 1, 5) && !workdays.matches(15, 8, 1, 1, 6));
        let weekend = Cron::parse("weekends 10:00").unwrap();
        assert!(weekend.matches(0, 10, 1, 1, 0) && weekend.matches(0, 10, 1, 1, 6));
        assert!(Cron::parse("sat,sun 10:30")
            .unwrap()
            .matches(30, 10, 2, 2, 6));
        assert!(Cron::parse("25:00").is_none());
        assert!(Cron::parse("noon").is_none());
    }

    #[test]
    fn cron_expressions() {
        let every_quarter = Cron::parse("*/15 * * * *").unwrap();
        assert!(every_quarter.matches(45, 3, 9, 9, 2));
        assert!(!every_quarter.matches(46, 3, 9, 9, 2));
        let workday_nine = Cron::parse("0 9 * * 1-5").unwrap();
        assert!(workday_nine.matches(0, 9, 4, 5, 1));
        assert!(!workday_nine.matches(0, 9, 4, 5, 0));
        let sunday = Cron::parse("0 12 * * 7").unwrap();
        assert!(sunday.matches(0, 12, 1, 1, 0));
        let first_or_monday = Cron::parse("0 0 1 * mon").unwrap();
        assert!(first_or_monday.matches(0, 0, 1, 3, 4));
        assert!(first_or_monday.matches(0, 0, 9, 3, 1));
        assert!(!first_or_monday.matches(0, 0, 9, 3, 2));
        assert!(Cron::parse("0 9 * *").is_none());
        assert!(Cron::parse("61 * * * *").is_none());
        assert!(Cron::parse("0 9 * * fri-mon").is_none());
    }
}
