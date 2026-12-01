//! Local wall-clock conversion for provider reset times and their display.
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Month number (1-12) for an English month name or its three-letter prefix.
pub(crate) fn month(name: &str) -> Option<u32> {
    let prefix = name.get(..3)?;
    MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(prefix))
        .map(|i| i as u32 + 1)
}

/// The local UTC offset in force at `at`; UTC when the system cannot tell.
fn offset_at(at: OffsetDateTime) -> UtcOffset {
    UtcOffset::local_offset_at(at).unwrap_or(UtcOffset::UTC)
}

fn local(ms: i64) -> OffsetDateTime {
    let utc = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .expect("epoch milliseconds map to one instant");
    utc.to_offset(offset_at(utc))
}

/// Epoch milliseconds for a local date and time, honouring the local time zone. A time the
/// clocks skip has no instant; a time they repeat means its first occurrence.
pub(crate) fn local_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Option<i64> {
    let month = Month::try_from(u8::try_from(month).ok()?).ok()?;
    let date = Date::from_calendar_date(year, month, u8::try_from(day).ok()?).ok()?;
    let time = Time::from_hms(u8::try_from(hour).ok()?, u8::try_from(minute).ok()?, 0).ok()?;
    let wall = PrimitiveDateTime::new(date, time);
    // The offset a day either side covers both sides of a clock change; the larger offset
    // gives the earlier instant, so it is tried first.
    let around = wall.assume_utc();
    let mut offsets = [
        offset_at(around - time::Duration::DAY),
        offset_at(around + time::Duration::DAY),
    ];
    offsets.sort_by_key(|offset| std::cmp::Reverse(offset.whole_seconds()));
    offsets.into_iter().find_map(|offset| {
        let at = wall.assume_offset(offset);
        (offset_at(at) == offset).then(|| (at.unix_timestamp_nanos() / 1_000_000) as i64)
    })
}

/// The local date of an instant as (year, month, day).
pub(crate) fn local_date(ms: i64) -> (i32, u32, u32) {
    let at = local(ms);
    (
        at.year(),
        u32::from(u8::from(at.month())),
        u32::from(at.day()),
    )
}

/// "Oct 26 23:32", with the year when it differs from `now_ms`'s year. The day always has
/// two digits ("Dec 01 08:05"), so text and columns around a date do not shift with it.
pub(crate) fn format_local(ms: i64, now_ms: i64) -> String {
    let at = local(ms);
    let day = format!(
        "{} {:02}",
        MONTHS[usize::from(u8::from(at.month())) - 1],
        at.day()
    );
    let clock = format!("{:02}:{:02}", at.hour(), at.minute());
    if at.year() == local(now_ms).year() {
        format!("{day} {clock}")
    } else {
        format!("{day} {} {clock}", at.year())
    }
}

/// Compact remaining time: "45s", "12m", "3h 5m", "6d 4h".
pub(crate) fn format_remaining(seconds: i64) -> String {
    let (d, h, m) = (
        seconds / 86_400,
        seconds % 86_400 / 3600,
        seconds % 3600 / 60,
    );
    match (d, h, m) {
        (0, 0, 0) => format!("{}s", seconds.max(0)),
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_round_trip_and_remaining() {
        let ms = local_ms(2026, 10, 26, 23, 32).unwrap();
        let now = local_ms(2026, 10, 20, 18, 0).unwrap();
        assert_eq!(format_local(ms, now), "Oct 26 23:32");
        let first = local_ms(2026, 12, 1, 8, 5).unwrap();
        assert_eq!(format_local(first, now), "Dec 01 08:05");
        assert_eq!(format_local(first, now).len(), format_local(ms, now).len());
        assert_eq!(
            format_local(ms, local_ms(2025, 1, 1, 0, 0).unwrap()),
            "Oct 26 2026 23:32"
        );
        assert_eq!(local_date(ms), (2026, 10, 26));
        assert_eq!(month("october"), Some(10));
        assert_eq!(month("Xy"), None);
        assert_eq!(format_remaining(45), "45s");
        assert_eq!(format_remaining(3 * 3600 + 5 * 60), "3h 5m");
        assert_eq!(format_remaining(6 * 86_400 + 4 * 3600 + 59), "6d 4h");
    }
}
