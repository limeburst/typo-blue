//! Dates as people in Seoul say them. Days are counted in Seoul, wherever
//! the server or the reader is; Seoul has no daylight saving, so it is
//! always nine hours ahead of UTC.

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, Utc};

pub fn seoul() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).expect("+09:00 is an offset")
}

pub fn in_seoul(date: DateTime<Utc>) -> DateTime<FixedOffset> {
    date.with_timezone(&seoul())
}

/// The day in Seoul a moment falls on.
pub fn seoul_day(date: DateTime<Utc>) -> NaiveDate {
    in_seoul(date).date_naive()
}

pub fn weekday_ko(date: NaiveDate) -> &'static str {
    ["월", "화", "수", "목", "금", "토", "일"][date.weekday().num_days_from_monday() as usize]
}

#[derive(Clone, Copy, Default)]
pub struct DateStyle {
    /// 오늘 or 어제 for those days: only on pages rendered per request,
    /// never on a permalink.
    pub relative: bool,
    pub weekday: bool,
    pub time: bool,
    /// Whether to show the year; by default, only outside the current year.
    pub year: Option<bool>,
}

/// "9월 24일", or "2024년 3월 14일" outside the current year, with the
/// weekday ("9월 24일 목") and the time ("9월 24일 14:05") as asked.
pub fn format_date(date: DateTime<Utc>, style: DateStyle) -> String {
    format_date_at(date, style, Utc::now())
}

pub fn format_date_at(date: DateTime<Utc>, style: DateStyle, now: DateTime<Utc>) -> String {
    let local = in_seoul(date);
    let suffix = if style.time {
        format!(" {}", local.format("%H:%M"))
    } else {
        String::new()
    };
    if style.relative
        && let Some(relative) = relative_day_at(date, now)
    {
        return format!("{relative}{suffix}");
    }
    let day = local.date_naive();
    let show_year = style
        .year
        .unwrap_or_else(|| day.year() != seoul_day(now).year());
    let mut out = if show_year {
        format!("{}년 {}월 {}일", day.year(), day.month(), day.day())
    } else {
        format!("{}월 {}일", day.month(), day.day())
    };
    if style.weekday {
        out.push(' ');
        out.push_str(weekday_ko(day));
    }
    out + &suffix
}

/// 오늘 or 어제 when the date falls on one of those days in Seoul.
pub fn relative_day(date: DateTime<Utc>) -> Option<&'static str> {
    relative_day_at(date, Utc::now())
}

fn relative_day_at(date: DateTime<Utc>, now: DateTime<Utc>) -> Option<&'static str> {
    let day = seoul_day(date);
    if day == seoul_day(now) {
        Some("오늘")
    } else if day == seoul_day(now - Duration::days(1)) {
        Some("어제")
    } else {
        None
    }
}

/// "8월", or "2025년 12월" outside the current year.
pub fn format_month(date: DateTime<Utc>) -> String {
    let day = seoul_day(date);
    if day.year() == seoul_day(Utc::now()).year() {
        format!("{}월", day.month())
    } else {
        format!("{}년 {}월", day.year(), day.month())
    }
}

/// "2024년 3월 14일", always with the year.
pub fn format_full(date: DateTime<Utc>) -> String {
    let day = seoul_day(date);
    format!("{}년 {}월 {}일", day.year(), day.month(), day.day())
}

pub fn format_iso_day(date: DateTime<Utc>) -> String {
    seoul_day(date).format("%Y-%m-%d").to_string()
}

pub fn format_time(date: DateTime<Utc>) -> String {
    in_seoul(date).format("%H:%M").to_string()
}

/// A group of items for one day, or for one month once they are old.
pub struct Group<T> {
    pub key: String,
    pub month: bool,
    pub date: DateTime<Utc>,
    pub items: Vec<T>,
}

/// Items in order, grouped by day in Seoul while they are under
/// `recent_days` days old and by month after that, so that an old list does
/// not become a heading per item.
pub fn group_by_recency<T>(
    items: Vec<T>,
    date_of: impl Fn(&T) -> DateTime<Utc>,
    recent_days: i64,
) -> Vec<Group<T>> {
    let today = seoul_day(Utc::now());
    let mut groups: Vec<Group<T>> = Vec::new();
    for item in items {
        let date = date_of(&item);
        let day = seoul_day(date);
        let month = (today - day).num_days() >= recent_days;
        let key = if month {
            day.format("%Y-%m").to_string()
        } else {
            day.format("%Y-%m-%d").to_string()
        };
        match groups.last_mut() {
            Some(last) if last.key == key => last.items.push(item),
            _ => groups.push(Group {
                key,
                month,
                date,
                items: vec![item],
            }),
        }
    }
    groups
}

/// The label of a day's group: "오늘 9월 27일 일", or "9월 25일 목".
pub fn day_label(date: DateTime<Utc>) -> (Option<&'static str>, String) {
    (
        relative_day(date),
        format_date(
            date,
            DateStyle {
                weekday: true,
                ..DateStyle::default()
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn days_are_seoul_days() {
        // 2025-03-14 23:30 UTC is the 15th in Seoul.
        let now = at("2025-06-01T00:00:00Z");
        assert_eq!(
            format_date_at(at("2025-03-14T23:30:00Z"), DateStyle::default(), now),
            "3월 15일"
        );
        assert_eq!(
            format_date_at(
                at("2024-03-14T03:00:00Z"),
                DateStyle {
                    weekday: true,
                    time: true,
                    ..DateStyle::default()
                },
                now
            ),
            "2024년 3월 14일 목 12:00"
        );
        assert_eq!(
            format_date_at(
                at("2025-05-31T16:00:00Z"),
                DateStyle {
                    relative: true,
                    ..DateStyle::default()
                },
                now
            ),
            "오늘"
        );
    }
}
