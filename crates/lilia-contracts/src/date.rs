use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{ProductError, ProductResult};

/// A day in the calendar of whoever reads it, without a time zone. Written `2026-01-31`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalDate {
    year: u16,
    month: u8,
    day: u8,
}

impl LocalDate {
    /// Fails for a day that does not exist.
    pub fn new(year: u16, month: u8, day: u8) -> ProductResult<Self> {
        let is_leap =
            year.is_multiple_of(4) && !year.is_multiple_of(100) || year.is_multiple_of(400);
        let days = match month {
            2 if is_leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => 0,
        };
        if !(1..=9999).contains(&year) || !(1..=days).contains(&day) {
            return Err(invalid(&format!("{year:04}-{month:02}-{day:02}")));
        }
        Ok(Self { year, month, day })
    }

    /// The day `days` after 1970-01-01. For today, add the offset of the local time zone to the Unix
    /// time before dividing.
    pub fn from_unix_days(days: i64) -> ProductResult<Self> {
        const ERA: i64 = 146_097;
        let outside = || invalid(&format!("day {days}"));
        let number = days.checked_add(719_468).ok_or_else(outside)?;
        let (era, rest) = (number.div_euclid(ERA), number.rem_euclid(ERA));
        let year = (rest - rest / 1_460 + rest / 36_524 - rest / 146_096) / 365;
        let of_year = rest - (365 * year + year / 4 - year / 100);
        let month = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month + 2) / 5 + 1;
        let month = if month < 10 { month + 3 } else { month - 9 };
        let year = era * 400 + year + i64::from(month <= 2);
        let year = u16::try_from(year).map_err(|_| outside())?;
        Self::new(year, month as u8, day as u8)
    }

    /// Below 0 if `other` is earlier.
    pub fn days_until(self, other: Self) -> i64 {
        other.number() - self.number()
    }

    /// Counts the days, with years that start in March so that the leap day comes last.
    fn number(self) -> i64 {
        let month = (i64::from(self.month) + 9) % 12;
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        365 * year + year / 4 - year / 100
            + year / 400
            + (153 * month + 2) / 5
            + i64::from(self.day)
    }
}

impl FromStr for LocalDate {
    type Err = ProductError;

    fn from_str(text: &str) -> ProductResult<Self> {
        let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        let mut parts = text.split('-');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(year), Some(month), Some(day), None)
                if [year.len(), month.len(), day.len()] == [4, 2, 2]
                    && [year, month, day].into_iter().all(digits) =>
            {
                let number = |part: &str| part.parse().map_err(|_| invalid(text));
                let year = year.parse().map_err(|_| invalid(text))?;
                Self::new(year, number(month)?, number(day)?)
            }
            _ => Err(invalid(text)),
        }
    }
}

impl fmt::Display for LocalDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl Serialize for LocalDate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for LocalDate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

fn invalid(text: &str) -> ProductError {
    ProductError::InvalidInput {
        field: "date".into(),
        message: format!("`{text}` is not a date like 2026-01-31"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_days_that_exist_are_dates_and_they_compare_in_time() {
        for text in ["2026-01-31", "2028-02-29", "2000-02-29", "0001-12-01"] {
            assert_eq!(text.parse::<LocalDate>().unwrap().to_string(), text);
        }
        for text in [
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-04-31",
            "2026-04-00",
            "0000-01-01",
            "2026-1-31",
            "+026-01-31",
            "2026-01-31T00:00",
            "2026-01-31-1",
            "明天",
            "",
        ] {
            assert!(text.parse::<LocalDate>().is_err(), "{text}");
        }
        let day = |text: &str| text.parse::<LocalDate>().unwrap();
        assert!(day("2026-09-30") < day("2026-10-01"));
        assert!(day("2026-12-31") < day("2027-01-01"));
        for (from, to, days) in [
            ("2026-12-24", "2026-12-24", 0),
            ("2026-12-31", "2027-01-01", 1),
            ("2026-03-01", "2026-02-28", -1),
            ("2028-02-28", "2028-03-01", 2),
            ("2000-01-01", "2026-12-24", 9854),
            ("1900-01-01", "2000-01-01", 36_524),
        ] {
            assert_eq!(day(from).days_until(day(to)), days, "{from} {to}");
        }
    }

    #[test]
    fn unix_days_run_through_the_calendar_without_gaps() {
        let first = LocalDate::from_unix_days(0).unwrap();
        assert_eq!(first.to_string(), "1970-01-01");
        for days in -40_000..80_000 {
            let date = LocalDate::from_unix_days(days).unwrap();
            assert_eq!(first.days_until(date), days);
            assert_eq!(date.to_string().parse::<LocalDate>().unwrap(), date);
        }
        for outside in [i64::MIN, -800_000, 3_000_000, i64::MAX] {
            assert!(LocalDate::from_unix_days(outside).is_err());
        }
    }
}
