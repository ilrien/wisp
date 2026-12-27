//! The five-field cron grammar (`docs/design/schedules-v0.md`).
//!
//! Semantics are pinned here rather than borrowed from another cron's
//! ambiguous corner: dom/dow OR when both are restricted, day-of-week
//! normalised so 7 reads as Sunday, steps starting from the range's
//! start, names only where the field has names, and every out-of-range
//! value a refusal naming the field.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

/// One field's allowed range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldBounds {
    pub low: u32,
    pub high: u32,
}

impl FieldBounds {
    fn contains(self, value: u32) -> bool {
        value >= self.low && value <= self.high
    }
}

const MINUTE: FieldBounds = FieldBounds { low: 0, high: 59 };
const HOUR: FieldBounds = FieldBounds { low: 0, high: 23 };
const DOM: FieldBounds = FieldBounds { low: 1, high: 31 };
const MONTH: FieldBounds = FieldBounds { low: 1, high: 12 };
/// Parsed allowing 7, then normalised: 7 *is* Sunday.
const DOW_RAW: FieldBounds = FieldBounds { low: 0, high: 7 };

/// A cron error: which field, and what is wrong with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronError {
    pub field: &'static str,
    pub detail: String,
}

impl fmt::Display for CronError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} field: {}", self.field, self.detail)
    }
}

impl std::error::Error for CronError {}

static MONTH_NAMES: LazyLock<BTreeMap<&'static str, u32>> = LazyLock::new(|| {
    [
        ("jan", 1),
        ("feb", 2),
        ("mar", 3),
        ("apr", 4),
        ("may", 5),
        ("jun", 6),
        ("jul", 7),
        ("aug", 8),
        ("sep", 9),
        ("oct", 10),
        ("nov", 11),
        ("dec", 12),
    ]
    .into_iter()
    .collect()
});

static DOW_NAMES: LazyLock<BTreeMap<&'static str, u32>> = LazyLock::new(|| {
    [
        ("sun", 0),
        ("mon", 1),
        ("tue", 2),
        ("wed", 3),
        ("thu", 4),
        ("fri", 5),
        ("sat", 6),
    ]
    .into_iter()
    .collect()
});

/// One parsed field: a list of (low, high, step) ranges that expand.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    bounds: FieldBounds,
    ranges: Vec<(u32, u32, u32)>,
    /// Day-of-week only: 7 folds to Sunday before matching.
    sunday: bool,
}

impl Field {
    /// Whether the field is `*`: the dom/dow OR test reads this, not
    /// whether expansion covered everything.
    fn is_star(&self) -> bool {
        self.ranges.len() == 1
            && self.ranges[0].0 == self.bounds.low
            && self.ranges[0].1 == self.bounds.high
            && self.ranges[0].2 == 1
    }

    fn values(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for (low, high, step) in &self.ranges {
            let mut value = *low;
            while value <= *high {
                let hit = if self.sunday { sunday(value) } else { value };
                out.push(hit);
                value += step;
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

fn sunday(value: u32) -> u32 {
    if value == 7 {
        0
    } else {
        value
    }
}

fn literal_value(text: &str, bounds: FieldBounds, name: &'static str) -> Result<u32, CronError> {
    let lower = text.to_ascii_lowercase();
    if name == "month" {
        if let Some(value) = MONTH_NAMES.get(lower.as_str()) {
            return Ok(*value);
        }
    }
    if name == "day-of-week" {
        if let Some(value) = DOW_NAMES.get(lower.as_str()) {
            return Ok(*value);
        }
    }
    let value: u32 = text.parse().map_err(|_| CronError {
        field: name,
        detail: format!("{text:?} is not a number or a field name"),
    })?;
    if bounds.contains(value) {
        Ok(value)
    } else {
        Err(CronError {
            field: name,
            detail: format!("value {value} outside {}-{}", bounds.low, bounds.high),
        })
    }
}

impl Field {
    /// Parses one field: `*`, a literal, a range, steps, and comma lists.
    fn parse(text: &str, bounds: FieldBounds, name: &'static str) -> Result<Self, CronError> {
        let fail = |detail: String| CronError {
            field: name,
            detail,
        };
        let mut ranges = Vec::new();
        for part in text.split(',') {
            if part.is_empty() {
                return Err(fail("empty list member".to_string()));
            }
            let (range, step, stepped) = match part.split_once('/') {
                Some((range, step)) => (range, step, true),
                None => (part, "1", false),
            };
            let step: u32 = step
                .parse()
                .map_err(|_| fail(format!("step {step:?} is not a number")))?;
            if step == 0 {
                return Err(fail("step must be at least 1".to_string()));
            }
            let (low, high) = match range {
                "*" => (bounds.low, bounds.high),
                literal => match literal.split_once('-') {
                    Some((left, right)) => {
                        let low = literal_value(left, bounds, name)?;
                        let high = literal_value(right, bounds, name)?;
                        if low > high {
                            return Err(fail(format!("range {low}-{high} is reversed")));
                        }
                        (low, high)
                    }
                    None => {
                        let value = literal_value(literal, bounds, name)?;
                        if stepped {
                            (value, bounds.high)
                        } else {
                            (value, value)
                        }
                    }
                },
            };
            if low < bounds.low || high > bounds.high {
                return Err(fail(format!(
                    "value {low}-{high} outside {}-{}",
                    bounds.low, bounds.high
                )));
            }
            ranges.push((low, high, step));
        }
        Ok(Self {
            bounds,
            ranges,
            sunday: false,
        })
    }
}

/// One cron expression, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minute: Field,
    hour: Field,
    dom: Field,
    month: Field,
    dow: Field,
}

impl Cron {
    /// Parses a five-field cron expression.
    pub fn parse(text: &str) -> Result<Self, CronError> {
        let trimmed = text.trim();
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(CronError {
                field: "expression",
                detail: format!("five fields expected, found {}", fields.len()),
            });
        }
        let minute = Field::parse(fields[0], MINUTE, "minute")?;
        let hour = Field::parse(fields[1], HOUR, "hour")?;
        let dom = Field::parse(fields[2], DOM, "day-of-month")?;
        let month = Field::parse(fields[3], MONTH, "month")?;
        let mut dow = Field::parse(fields[4], DOW_RAW, "day-of-week")?;
        dow.sunday = true;
        Ok(Self {
            minute,
            hour,
            dom,
            month,
            dow,
        })
    }

    /// Whether a UTC minute matches.
    pub fn matches(&self, minute: u64) -> bool {
        let (y, m, d, hh, mm) = civil_from_minute(minute);
        if !self.minute.values().contains(&mm) {
            return false;
        }
        if !self.hour.values().contains(&hh) {
            return false;
        }
        if !self.month.values().contains(&m) {
            return false;
        }
        let dom_hits = self.dom.values().contains(&d);
        let dow_hits = self.dow.values().contains(&weekday_from_civil(y, m, d));
        if self.dom.is_star() || self.dow.is_star() {
            dom_hits && dow_hits
        } else {
            dom_hits || dow_hits
        }
    }

    /// The next matching minute strictly after `after`.
    pub fn next_after(&self, after: u64) -> Option<u64> {
        let limit = after + 60 * 24 * 366 * 4;
        let mut probe = after + 1;
        while probe <= limit {
            if self.matches(probe) {
                return Some(probe);
            }
            probe += 1;
        }
        None
    }
}

/// Days from civil (Howard Hinnant's algorithm), days since 1970-01-01.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m as i64 - 3 } else { m as i64 + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The civil date and time for a UTC minute since the epoch.
pub fn civil_from_minute(minute: u64) -> (i64, u32, u32, u32, u32) {
    let days = (minute / 1440) as i64;
    let rem = minute % 1440;
    let hh = (rem / 60) as u32;
    let mm = (rem % 60) as u32;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, hh, mm)
}

/// Day of week for a civil date: 0 is Sunday.
pub fn weekday_from_civil(y: i64, m: u32, d: u32) -> u32 {
    let days = days_from_civil(y, m, d);
    (days + 4).rem_euclid(7) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Cron {
        Cron::parse(text).expect("parses")
    }

    fn at(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> u64 {
        let days = days_from_civil(year, month, day);
        (days as u64) * 1440 + (hour as u64) * 60 + minute as u64
    }

    #[test]
    fn every_minute_matches_every_minute() {
        let cron = parse("* * * * *");
        for minute in [0u64, 1, 59, 60, 1439, 1440, 100000] {
            assert!(cron.matches(minute), "minute {minute} matches");
        }
    }

    #[test]
    fn literal_fields_match_only_their_value() {
        let cron = parse("30 2 1 1 0");
        assert!(cron.matches(at(2026, 1, 1, 2, 30)));
        assert!(!cron.matches(at(2026, 1, 1, 2, 31)));
        assert!(!cron.matches(at(2026, 1, 2, 2, 30)));
    }

    #[test]
    fn ranges_and_steps_expand_from_the_range_start() {
        let cron = parse("5/20 * * * *");
        let hits: Vec<u32> = (0..60).filter(|m| cron.matches(*m as u64)).collect();
        assert_eq!(hits, vec![5u32, 25, 45]);
        let stepped = parse("0-30/10 * * * *");
        let hits: Vec<u32> = (0..60).filter(|m| stepped.matches(*m as u64)).collect();
        assert_eq!(hits, vec![0u32, 10, 20, 30]);
        let starred = parse("*/15 * * * *");
        let hits: Vec<u32> = (0..60).filter(|m| starred.matches(*m as u64)).collect();
        assert_eq!(hits, vec![0u32, 15, 30, 45]);
    }

    #[test]
    fn lists_union_members() {
        let cron = parse("1,15,30 * * * *");
        let hits: Vec<u32> = (0..60).filter(|m| cron.matches(*m as u64)).collect();
        assert_eq!(hits, vec![1u32, 15, 30]);
        let mixed = parse("1-5,10-20/2 * * * *");
        let hits: Vec<u32> = (0..60).filter(|m| mixed.matches(*m as u64)).collect();
        assert_eq!(hits, vec![1u32, 2, 3, 4, 5, 10, 12, 14, 16, 18, 20]);
    }

    #[test]
    fn month_names_are_case_insensitive() {
        let cron = parse("0 0 1 jan *");
        assert!(cron.matches(at(2026, 1, 1, 0, 0)));
        assert!(!cron.matches(at(2026, 2, 1, 0, 0)));
        let upper = parse("0 0 1 DEC *");
        assert!(upper.matches(at(2026, 12, 1, 0, 0)));
    }

    #[test]
    fn day_of_week_names_and_seven_as_sunday() {
        let sunday = parse("0 0 * * sun");
        let saturday = parse("0 0 * * sat");
        let seven = parse("0 0 * * 7");
        let zero = parse("0 0 * * 0");
        // 2026-12-27 is a Sunday.
        let day = at(2026, 12, 27, 0, 0);
        assert!(sunday.matches(day), "sun matches Sunday");
        assert!(seven.matches(day), "7 is Sunday");
        assert!(zero.matches(day), "0 is Sunday");
        assert!(!saturday.matches(day), "sat does not match Sunday");
    }

    #[test]
    fn dom_and_dow_or_when_both_restricted() {
        // 2026-12-27 is Sunday the 27th.
        let day = at(2026, 12, 27, 0, 0);
        let dom_only = parse("0 0 27 * *");
        assert!(dom_only.matches(day));
        let dow_only = parse("0 0 * * sun");
        assert!(dow_only.matches(day));
        let both = parse("0 0 27 * sun");
        assert!(both.matches(day), "dom OR dow fires");
        let both_other = parse("0 0 28 * sun");
        assert!(both_other.matches(day), "dow alone fires when dom does not");
        let both_neither = parse("0 0 28 * mon");
        assert!(!both_neither.matches(day));
        // A star dom with restricted dow is AND, not OR.
        let star_dom = parse("0 0 * * sun");
        assert!(star_dom.matches(day));
        let star_dow = parse("0 0 27 * *");
        assert!(star_dow.matches(day));
    }

    #[test]
    fn out_of_range_values_refuse() {
        for bad in [
            "60 * * * *",
            "* 24 * * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
        ] {
            assert!(Cron::parse(bad).is_err(), "{bad} refuses");
        }
        for good in ["59 23 31 12 7", "0 0 1 1 0"] {
            assert!(Cron::parse(good).is_ok(), "{good} parses");
        }
    }

    #[test]
    fn reversed_ranges_and_bad_steps_refuse() {
        assert!(Cron::parse("5-1 * * * *").is_err());
        assert!(Cron::parse("*/0 * * * *").is_err());
        assert!(Cron::parse("*/x * * * *").is_err());
        assert!(Cron::parse("1,,2 * * * *").is_err());
        assert!(Cron::parse("* * * *").is_err());
        assert!(Cron::parse("* * * * * *").is_err());
    }

    #[test]
    fn unknown_names_refuse_in_fields_without_names() {
        assert!(Cron::parse("jan * * * *").is_err(), "jan is not a minute");
        assert!(
            Cron::parse("* * * mon *").is_err(),
            "mon is not a day-of-month"
        );
        assert!(Cron::parse("* * * jan *").is_ok());
        assert!(Cron::parse("* * * * mon").is_ok());
    }

    #[test]
    fn next_after_walks_forward() {
        let cron = parse("30 2 * * *");
        let start = at(2026, 1, 1, 2, 30);
        let next = cron.next_after(start).expect("a next fire exists");
        let (y, m, d, hh, mm) = civil_from_minute(next);
        assert_eq!((y, m, d, hh, mm), (2026, 1, 2, 2, 30));
    }

    #[test]
    fn february_thirty_first_refuses_at_parse_not_match() {
        assert!(Cron::parse("* * 31 2 *").is_ok(), "31 in February parses");
        let cron = parse("* * 31 2 *");
        assert!(!cron.matches(at(2026, 2, 28, 0, 0)));
    }
}
