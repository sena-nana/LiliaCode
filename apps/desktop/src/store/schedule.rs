//! When an automation runs, in the words of the user.

use std::collections::BTreeSet;

use lilia_contracts::{LocalDate, TaskEvent};
use lilia_harness::automation_service::{
    local_timezone_offset_secs, next_cron_run_after_ms_in_timezone,
};
use nana_ui::runtime::view::Store;

use super::{local_date, local_time};

const MINUTE_SECS: u64 = 60;
const HOUR_SECS: u64 = 3_600;
const DAY_SECS: u64 = 86_400;
const WORKDAYS: [u8; 5] = [1, 2, 3, 4, 5];
const WEEKEND: [u8; 2] = [6, 7];
const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// How the user chooses the time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rhythm {
    #[default]
    Daily,
    Workdays,
    Weekly,
    Monthly,
    Every,
    Once,
    TaskReady,
    TaskDone,
    Custom,
}

impl Rhythm {
    pub const ALL: [Self; 9] = [
        Self::Daily,
        Self::Workdays,
        Self::Weekly,
        Self::Monthly,
        Self::Every,
        Self::Once,
        Self::TaskReady,
        Self::TaskDone,
        Self::Custom,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Daily => "每天",
            Self::Workdays => "每个工作日",
            Self::Weekly => "每周",
            Self::Monthly => "每月",
            Self::Every => "每隔",
            Self::Once => "只运行一次",
            Self::TaskReady => "任务可以开始时",
            Self::TaskDone => "任务完成时",
            Self::Custom => "自定义",
        }
    }

    /// Whether it runs because of a task, which it then works on.
    pub const fn event(self) -> Option<TaskEvent> {
        match self {
            Self::TaskReady => Some(TaskEvent::Ready),
            Self::TaskDone => Some(TaskEvent::Done),
            _ => None,
        }
    }

    /// Whether it follows a clock that can be in another time zone.
    pub const fn has_clock(self) -> bool {
        !matches!(
            self,
            Self::Every | Self::Once | Self::TaskReady | Self::TaskDone
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TimeUnit {
    /// Only for what was entered before there were units.
    Seconds,
    Minutes,
    #[default]
    Hours,
    Days,
}

impl TimeUnit {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Seconds => "秒",
            Self::Minutes => "分钟",
            Self::Hours => "小时",
            Self::Days => "天",
        }
    }

    const fn secs(self) -> u64 {
        match self {
            Self::Seconds => 1,
            Self::Minutes => MINUTE_SECS,
            Self::Hours => HOUR_SECS,
            Self::Days => DAY_SECS,
        }
    }

    /// The largest unit `secs` is a multiple of.
    fn of(secs: u64) -> Self {
        [Self::Days, Self::Hours, Self::Minutes]
            .into_iter()
            .find(|unit| secs.is_multiple_of(unit.secs()))
            .unwrap_or(Self::Seconds)
    }
}

/// What the user entered. The parts the rhythm does not need keep what was entered in them.
#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct Schedule {
    pub rhythm: Rhythm,
    pub time: String,
    /// The day of the only run.
    pub date: Option<LocalDate>,
    /// 1 is Monday and 7 Sunday.
    pub weekdays: BTreeSet<u8>,
    pub month_day: String,
    pub every: String,
    pub unit: TimeUnit,
    /// Minute, hour, day, month and weekday.
    pub rule: String,
    /// Empty for that of this computer.
    pub timezone: String,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            rhythm: Rhythm::Daily,
            time: "9:00".into(),
            date: None,
            weekdays: BTreeSet::from([1]),
            month_day: "1".into(),
            every: "1".into(),
            unit: TimeUnit::Hours,
            rule: String::new(),
            timezone: String::new(),
        }
    }
}

/// A schedule as it is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoredSchedule {
    Interval(u64),
    /// Unix epoch milliseconds.
    Once(u64),
    Event(TaskEvent),
    Rule {
        rule: String,
        timezone: Option<String>,
    },
}

impl Schedule {
    pub fn of(interval_secs: u64, rule: Option<&str>, timezone: Option<&str>) -> Self {
        let mut schedule = Self {
            timezone: timezone.unwrap_or_default().to_owned(),
            ..Self::default()
        };
        let Some(rule) = rule else {
            let secs = interval_secs.max(MINUTE_SECS);
            schedule.rhythm = Rhythm::Every;
            schedule.unit = TimeUnit::of(secs);
            schedule.every = (secs / schedule.unit.secs()).to_string();
            return schedule;
        };
        let single = |times: &[(u8, u8)]| match times {
            [time] => Some(time_text(*time)),
            _ => None,
        };
        let parsed = Rule::parse(rule);
        let (rhythm, time) = match &parsed {
            Some(Rule::Daily(times)) => (Rhythm::Daily, single(times)),
            Some(Rule::Weekly(days, times)) => {
                if days.iter().eq(&WORKDAYS) {
                    (Rhythm::Workdays, single(times))
                } else {
                    schedule.weekdays = days.clone();
                    (Rhythm::Weekly, single(times))
                }
            }
            Some(Rule::Monthly(day, time)) => {
                schedule.month_day = day.to_string();
                (Rhythm::Monthly, Some(time_text(*time)))
            }
            _ => (Rhythm::Custom, None),
        };
        match time {
            Some(time) => {
                schedule.rhythm = rhythm;
                schedule.time = time;
            }
            None => {
                schedule.rhythm = Rhythm::Custom;
                schedule.rule = rule.to_owned();
            }
        }
        schedule
    }

    pub fn once(at_ms: u64) -> Self {
        Self {
            rhythm: Rhythm::Once,
            time: time_text(local_time(at_ms as i64)),
            date: Some(local_date(at_ms as i64)),
            ..Self::default()
        }
    }

    pub fn on(event: TaskEvent) -> Self {
        Self {
            rhythm: match event {
                TaskEvent::Ready => Rhythm::TaskReady,
                TaskEvent::Done => Rhythm::TaskDone,
            },
            ..Self::default()
        }
    }

    fn once_at(&self) -> Option<u64> {
        let (hour, minute) = parse_time(&self.time)?;
        let day = LocalDate::from_unix_days(0).ok()?.days_until(self.date?);
        let shown = day * DAY_SECS as i64 + i64::from(hour) * 3_600 + i64::from(minute) * 60;
        let offset = |at: i64| i64::from(local_timezone_offset_secs(at));
        // The offset is that of the moment itself, which only it tells.
        let at = shown - offset(shown - offset(shown));
        u64::try_from(at * 1_000).ok()
    }

    pub fn is_time_valid(&self) -> bool {
        parse_time(&self.time).is_some()
    }

    pub fn is_month_day_valid(&self) -> bool {
        parse_number(&self.month_day, 1, 31).is_some()
    }

    /// What is wrong with it, in words for the user.
    pub fn problem(&self) -> Option<&'static str> {
        match self.rhythm {
            Rhythm::Every if !self.is_interval_valid() => Some("间隔最短 1 分钟"),
            Rhythm::Custom if self.rule.trim().is_empty() => Some("请填写自定义时间"),
            Rhythm::Custom if !self.is_rule_valid() => {
                Some("需要分、时、日、月、星期五项，用空格分开")
            }
            Rhythm::Weekly if self.weekdays.is_empty() => Some("至少选择一天"),
            Rhythm::Monthly if !self.is_month_day_valid() => Some("日期从 1 到 31"),
            Rhythm::Once if self.date.is_none() => Some("请选择日期"),
            Rhythm::Daily | Rhythm::Workdays | Rhythm::Weekly | Rhythm::Monthly | Rhythm::Once
                if !self.is_time_valid() =>
            {
                Some("时间写成 9:00 这样")
            }
            _ if self.rhythm.has_clock() && !self.is_timezone_valid() => {
                Some("没有这个时区。可以填 UTC、+08:00 或 Asia/Shanghai")
            }
            _ => None,
        }
    }

    fn interval_secs(&self) -> Option<u64> {
        let count: u64 = self.every.trim().parse().ok()?;
        let secs = count.checked_mul(self.unit.secs())?;
        (MINUTE_SECS..=3_650 * DAY_SECS)
            .contains(&secs)
            .then_some(secs)
    }

    pub fn is_interval_valid(&self) -> bool {
        self.interval_secs().is_some()
    }

    pub fn is_timezone_valid(&self) -> bool {
        next_cron_run_after_ms_in_timezone("* * * * *", 0, Some(&self.timezone)).is_ok()
    }

    pub fn is_rule_valid(&self) -> bool {
        next_cron_run_after_ms_in_timezone(&self.rule, 0, Some("UTC")).is_ok()
    }

    /// `None` while something that is needed is missing or wrong.
    pub fn stored(&self) -> Option<StoredSchedule> {
        let at = |days: &str| {
            let (hour, minute) = parse_time(&self.time)?;
            Some(format!("{minute} {hour} {days}"))
        };
        let rule = match self.rhythm {
            Rhythm::Every => return self.interval_secs().map(StoredSchedule::Interval),
            Rhythm::Once => return self.once_at().map(StoredSchedule::Once),
            Rhythm::TaskReady => return Some(StoredSchedule::Event(TaskEvent::Ready)),
            Rhythm::TaskDone => return Some(StoredSchedule::Event(TaskEvent::Done)),
            Rhythm::Daily => at("* * *")?,
            Rhythm::Workdays => at("* * 1-5")?,
            Rhythm::Weekly => {
                let days: Vec<String> = self.weekdays.iter().map(u8::to_string).collect();
                let days = (!days.is_empty()).then(|| days.join(","))?;
                at(&format!("* * {days}"))?
            }
            Rhythm::Monthly => {
                let day = parse_number(&self.month_day, 1, 31)?;
                at(&format!("{day} * *"))?
            }
            Rhythm::Custom => {
                let rule = self.rule.trim().to_owned();
                self.is_rule_valid().then_some(rule)?
            }
        };
        let timezone = Some(self.timezone.trim())
            .filter(|zone| !zone.is_empty())
            .map(str::to_owned);
        self.is_timezone_valid()
            .then_some(StoredSchedule::Rule { rule, timezone })
    }

    /// The first time after `now_ms`. `None` if it depends on when the automation ran last.
    pub fn next_after(&self, now_ms: i64) -> Option<i64> {
        let (rule, timezone) = match self.stored()? {
            StoredSchedule::Rule { rule, timezone } => (rule, timezone),
            StoredSchedule::Once(at) => return Some(at as i64).filter(|at| *at > now_ms),
            StoredSchedule::Interval(_) | StoredSchedule::Event(_) => return None,
        };
        let now_ms = now_ms.max(0) as u64;
        next_cron_run_after_ms_in_timezone(&rule, now_ms, timezone.as_deref())
            .ok()
            .map(|at| at as i64)
    }
}

/// A rule that can be said in a few words.
#[derive(Debug, PartialEq, Eq)]
enum Rule {
    EveryMinutes(u8),
    EveryHours {
        hours: u8,
        minute: u8,
    },
    /// Hours and minutes.
    Daily(Vec<(u8, u8)>),
    Weekly(BTreeSet<u8>, Vec<(u8, u8)>),
    Monthly(u8, (u8, u8)),
}

impl Rule {
    fn parse(rule: &str) -> Option<Self> {
        let fields: Vec<&str> = rule.split_whitespace().collect();
        let &[minute, hour, day, "*", weekday] = fields.as_slice() else {
            return None;
        };
        let any_day = day == "*" && weekday == "*";
        if any_day && hour == "*" {
            if minute == "*" {
                return Some(Self::EveryMinutes(1));
            }
            if let Some(step) = parse_step(minute, 60) {
                return Some(Self::EveryMinutes(step));
            }
        }
        let minute = parse_number(minute, 0, 59)?;
        if any_day {
            let hours = if hour == "*" {
                Some(1)
            } else {
                parse_step(hour, 24)
            };
            if let Some(hours) = hours {
                return Some(Self::EveryHours { hours, minute });
            }
        }
        let hours = hour.split(',').map(|hour| parse_number(hour, 0, 23));
        let hours: BTreeSet<u8> = hours.collect::<Option<_>>()?;
        let times: Vec<(u8, u8)> = hours.into_iter().map(|hour| (hour, minute)).collect();
        match (day, weekday) {
            ("*", "*") => Some(Self::Daily(times)),
            ("*", weekdays) => {
                let days = parse_weekdays(weekdays)?;
                if days.len() == DAY_NAMES.len() {
                    return Some(Self::Daily(times));
                }
                Some(Self::Weekly(days, times))
            }
            (day, "*") => match times.as_slice() {
                [time] => Some(Self::Monthly(parse_number(day, 1, 31)?, *time)),
                _ => None,
            },
            _ => None,
        }
    }
}

fn parse_number(text: &str, least: u8, most: u8) -> Option<u8> {
    let number: u8 = text.trim().parse().ok()?;
    (least..=most).contains(&number).then_some(number)
}

/// Steps that do not divide `whole` are not evenly spaced.
fn parse_step(field: &str, whole: u8) -> Option<u8> {
    let step = parse_number(field.strip_prefix("*/")?, 1, whole - 1)?;
    whole.is_multiple_of(step).then_some(step)
}

fn parse_weekdays(field: &str) -> Option<BTreeSet<u8>> {
    let day = |text: &str| {
        let named = DAY_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(text));
        match named {
            Some(at) => Some(at as u8 + 1),
            None => parse_number(text, 0, 7),
        }
    };
    let mut days = BTreeSet::new();
    for part in field.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (day(first)?, day(last)?);
        if first > last {
            return None;
        }
        days.extend((first..=last).map(|day| if day == 0 { 7 } else { day }));
    }
    Some(days)
}

/// Hour and minute. Also takes the colon of a Chinese keyboard.
fn parse_time(text: &str) -> Option<(u8, u8)> {
    let text = text.replace('：', ":");
    let (hour, minute) = text.split_once(':')?;
    let minute = Some(minute.trim()).filter(|minute| minute.len() == 2)?;
    Some((parse_number(hour, 0, 23)?, parse_number(minute, 0, 59)?))
}

fn time_text((hour, minute): (u8, u8)) -> String {
    format!("{hour}:{minute:02}")
}

fn times_text(times: &[(u8, u8)]) -> String {
    let times: Vec<String> = times.iter().copied().map(time_text).collect();
    times.join("、")
}

pub const fn weekday_label(day: u8) -> &'static str {
    match day {
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        6 => "周六",
        _ => "周日",
    }
}

pub fn weekdays_text(days: &BTreeSet<u8>) -> String {
    let days: Vec<&str> = days.iter().copied().map(weekday_label).collect();
    days.join("、")
}

/// When an automation runs, as the user would say it.
pub fn schedule_text(interval_secs: u64, rule: Option<&str>, timezone: Option<&str>) -> String {
    let Some(rule) = rule else {
        let secs = interval_secs.max(1);
        let unit = TimeUnit::of(secs);
        return format!("每 {} {}", secs / unit.secs(), unit.label());
    };
    let said = match Rule::parse(rule) {
        Some(Rule::EveryMinutes(minutes)) => return format!("每 {minutes} 分钟"),
        Some(Rule::EveryHours { hours, minute }) => {
            let hours = match hours {
                1 => String::from("每小时"),
                hours => format!("每 {hours} 小时"),
            };
            match minute {
                0 => format!("{hours}整点"),
                minute => format!("{hours}的第 {minute} 分钟"),
            }
        }
        Some(Rule::Daily(times)) => format!("每天 {}", times_text(&times)),
        Some(Rule::Weekly(days, times)) => {
            let days = if days.iter().eq(&WORKDAYS) {
                String::from("每个工作日")
            } else if days.iter().eq(&WEEKEND) {
                String::from("每个周末")
            } else {
                format!("每{}", weekdays_text(&days))
            };
            format!("{days} {}", times_text(&times))
        }
        Some(Rule::Monthly(day, time)) => format!("每月 {day} 日 {}", time_text(time)),
        None => String::from("自定义时间"),
    };
    match timezone.map(str::trim).filter(|zone| !zone.is_empty()) {
        Some(zone) if !zone.eq_ignore_ascii_case("local") => format!("{said}（{zone}）"),
        _ => said,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schedule_is_said_in_words_where_that_is_possible() {
        for (rule, said) in [
            ("0 9 * * *", "每天 9:00"),
            ("5 9,18 * * *", "每天 9:05、18:05"),
            ("0 9 * * 1-5", "每个工作日 9:00"),
            ("30 8 * * MON", "每周一 8:30"),
            ("0 9 * * 0,3", "每周三、周日 9:00"),
            ("0 10 * * 6,7", "每个周末 10:00"),
            ("0 9 * * 0-6", "每天 9:00"),
            ("0 9 15 * *", "每月 15 日 9:00"),
            ("*/15 * * * *", "每 15 分钟"),
            ("0 * * * *", "每小时整点"),
            ("20 */6 * * *", "每 6 小时的第 20 分钟"),
            // Not evenly spaced, or on one of two kinds of days.
            ("*/7 * * * *", "自定义时间"),
            ("0 9 1 * 1", "自定义时间"),
            ("0 9 1 6 *", "自定义时间"),
        ] {
            assert_eq!(schedule_text(3600, Some(rule), None), said, "{rule}");
        }
        assert_eq!(schedule_text(7200, None, None), "每 2 小时");
        assert_eq!(schedule_text(90, None, None), "每 90 秒");
        assert_eq!(
            schedule_text(3600, Some("0 9 * * *"), Some("UTC")),
            "每天 9:00（UTC）"
        );
    }

    #[test]
    fn what_was_stored_stays_the_same_when_it_is_edited() {
        for rule in [
            "0 9 * * *",
            "0 9 * * 1-5",
            "30 8 * * 1,3",
            "0 9 15 * *",
            "5 9,18 * * *",
            "*/15 * * * *",
            "0 9 1 6 *",
        ] {
            let schedule = Schedule::of(3600, Some(rule), Some("UTC"));
            let stored = StoredSchedule::Rule {
                rule: rule.into(),
                timezone: Some("UTC".into()),
            };
            assert_eq!(schedule.stored(), Some(stored));
        }
        for secs in [60, 90, 5400, 7200, 172_800] {
            let stored = Schedule::of(secs, None, None).stored();
            assert_eq!(stored, Some(StoredSchedule::Interval(secs)));
        }
    }

    #[test]
    fn a_single_run_keeps_its_time() {
        let at = 1_790_000_000_000 / 60_000 * 60_000;
        let schedule = Schedule::once(at);
        assert_eq!(schedule.stored(), Some(StoredSchedule::Once(at)));
        assert_eq!(schedule.next_after(at as i64), None);
        let unset = Schedule {
            date: None,
            ..schedule
        };
        assert_eq!(unset.stored(), None);
    }

    #[test]
    fn a_schedule_that_never_fits_is_refused() {
        let mut schedule = Schedule {
            time: "25:00".into(),
            ..Schedule::default()
        };
        assert_eq!(schedule.stored(), None);
        schedule.time = "18：05".into();
        assert!(schedule.stored().is_some());
        schedule.timezone = "Nowhere".into();
        assert_eq!(schedule.stored(), None);
        schedule.timezone.clear();
        schedule.rhythm = Rhythm::Weekly;
        schedule.weekdays.clear();
        assert_eq!(schedule.stored(), None);
        schedule.rhythm = Rhythm::Every;
        schedule.unit = TimeUnit::Minutes;
        schedule.every = "0".into();
        assert_eq!(schedule.stored(), None);
        schedule.rhythm = Rhythm::Custom;
        schedule.rule = "0 0 31 2 *".into();
        assert_eq!(schedule.stored(), None);
    }
}
