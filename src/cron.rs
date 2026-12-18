//! 五段 cron（分 时 日 月 周），按指定时区算下一次到点。
//! 和常见 cron 一样：日和周都限定时，满足其一即可；其中一个以 * 开头时，两者都要满足。0 和 7 都是周日。
//! 夏令时向前拨而不存在的时刻跳过；向后拨而重复的时刻只算第一次。
use crate::constants::HORIZON;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, TimeZone};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq)]
pub struct Cron {
    minutes: Vec<u8>,
    hours: Vec<u8>,
    days: BTreeSet<u8>,
    months: BTreeSet<u8>,
    weekdays: BTreeSet<u8>,
    any_day: bool,
    any_weekday: bool,
}

fn field(text: &str, min: u32, max: u32) -> Option<BTreeSet<u8>> {
    let mut values = BTreeSet::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s >= 1)?),
            None => (part, 1),
        };
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)
        } else {
            let v = range.parse::<u32>().ok()?;
            // 单个数加步长：从它到上限。
            (v, if part.contains('/') { max } else { v })
        };
        if start < min || end > max || start > end {
            return None;
        }
        let mut v = start;
        while v <= end {
            values.insert(v as u8);
            v += step;
        }
    }
    Some(values)
}

pub fn parse(text: &str) -> Option<Cron> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let limits = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
    let mut sets = vec![];
    for (p, (lo, hi)) in parts.iter().zip(limits) {
        sets.push(field(p, lo, hi)?);
    }
    let mut weekdays = sets[4].clone();
    if weekdays.remove(&7) {
        weekdays.insert(0);
    }
    Some(Cron {
        minutes: sets[0].iter().copied().collect(),
        hours: sets[1].iter().copied().collect(),
        days: sets[2].clone(),
        months: sets[3].clone(),
        weekdays,
        any_day: parts[2].starts_with('*'),
        any_weekday: parts[4].starts_with('*'),
    })
}

impl Cron {
    fn on_day(&self, date: Date) -> bool {
        if !self.months.contains(&(date.month() as u8)) {
            return false;
        }
        let on_day = self.days.contains(&(date.day() as u8));
        let on_weekday = self
            .weekdays
            .contains(&(date.weekday().to_sunday_zero_offset() as u8));
        if self.any_day || self.any_weekday {
            on_day && on_weekday
        } else {
            on_day || on_weekday
        }
    }
}

/// 这个时区的钟第一次读到这个时刻的时间戳；这个时刻不存在（夏令时跳过）时为 None。
fn moment(dt: DateTime, tz: &TimeZone) -> Option<i64> {
    let amb = tz.to_ambiguous_zoned(dt);
    let z = match amb.offset() {
        AmbiguousOffset::Gap { .. } => return None,
        AmbiguousOffset::Fold { .. } => amb.earlier().ok()?,
        AmbiguousOffset::Unambiguous { .. } => amb.compatible().ok()?,
    };
    Some(z.timestamp().as_millisecond())
}

/// 严格晚于 after 的第一个到点时刻；永远不到时为 None。
pub fn next_run(cron: &Cron, after: i64, tz: &TimeZone) -> Option<i64> {
    let after_ts = Timestamp::from_millisecond(after).ok()?;
    let start = after_ts.to_zoned(tz.clone());
    let mut date = start.date();
    let (sh, sm) = (start.time().hour() as u8, start.time().minute() as u8);
    for day_index in 0..HORIZON {
        if day_index > 0 {
            date = date.tomorrow().ok()?;
        }
        if !cron.on_day(date) {
            continue;
        }
        for &hour in &cron.hours {
            if day_index == 0 && hour < sh {
                continue;
            }
            for &minute in &cron.minutes {
                if day_index == 0 && hour == sh && minute <= sm {
                    continue;
                }
                let dt = date.at(hour as i8, minute as i8, 0, 0);
                if let Some(at) = moment(dt, tz) {
                    if at > after {
                        return Some(at);
                    }
                }
            }
        }
    }
    None
}

/// due 已经到点时，due 到 now 之间最后一次到点的时刻：中台停了一阵再起来，欠下的只补一次。
pub fn latest_before(cron: &Cron, due: i64, now: i64, tz: &TimeZone) -> i64 {
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;
    for window in [HOUR, DAY, 32 * DAY, 400 * DAY, i64::MAX] {
        let mut latest = None;
        let mut at = if window == i64::MAX || now - window < due {
            Some(due)
        } else {
            next_run(cron, now - window, tz)
        };
        while let Some(t) = at {
            if t > now {
                break;
            }
            latest = Some(t);
            at = next_run(cron, t, tz);
        }
        if let Some(l) = latest {
            return l;
        }
    }
    due
}

#[cfg(test)]
#[path = "../test/cron.rs"]
mod tests;
