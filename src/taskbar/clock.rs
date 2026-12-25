//! The bar clock: its text and when to redraw it next.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx, GetUserDefaultLocaleName, TIME_FORMAT_FLAGS, TIME_NOSECONDS, TIME_NOTIMEMARKER};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{PCWSTR, w};

use crate::config::ClockDate;

const MINUTE_MS: u32 = 60_000;

/// Milliseconds from `sec:ms` past the minute to the next minute (1..=60000).
pub fn ms_to_next_minute(sec: u16, ms: u16) -> u32 {
    let into = u32::from(sec.min(59)) * 1_000 + u32::from(ms.min(999));
    MINUTE_MS - into
}

/// Milliseconds until the clock next changes.
pub fn delay_now() -> u32 {
    let t = unsafe { GetLocalTime() };
    ms_to_next_minute(t.wSecond, t.wMilliseconds)
}

/// (time, date) in the user's own formats, e.g. ("8:45 PM", "12/6/2026").
pub fn clock_text() -> (String, String) {
    (time_text(TIME_NOSECONDS), date_text())
}

/// The narrow bar's clock, as Windows shows it there: ("8:45", "12/6").
pub fn clock_text_short() -> (String, String) {
    let year = unsafe { GetLocalTime() }.wYear;
    (time_text(TIME_NOSECONDS | TIME_NOTIMEMARKER), strip_year(&date_text(), year))
}

/// A time of day (minutes from midnight) in the user's format.
pub fn time_of(minute: u16) -> String {
    let t = SYSTEMTIME { wHour: minute / 60 % 24, wMinute: minute % 60, ..Default::default() };
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&t), PCWSTR::null(), Some(&mut buf)) };
    wide_to_string(&buf, n)
}

// A null locale name is LOCALE_NAME_USER_DEFAULT.
fn time_text(flags: TIME_FORMAT_FLAGS) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), flags, None, PCWSTR::null(), Some(&mut buf)) };
    wide_to_string(&buf, n)
}

fn date_text() -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// Today as the closed island's clock shows it ("Mon 7 Dec"); empty when
/// only the time is wanted.
pub fn day_text(style: ClockDate) -> String {
    match style {
        ClockDate::None => String::new(),
        ClockDate::Weekday => date_picture(None, w!("ddd")),
        ClockDate::Day => date_picture(None, day_order(&user_locale())),
        ClockDate::Short => date_text(),
        ClockDate::Iso => date_picture(None, w!("yyyy-MM-dd")),
    }
}

/// The weekday, day and month in the order the language writes them: the dates
/// are in Windows' own language, so its locale decides.
fn day_order(locale: &str) -> PCWSTR {
    match locale.split('-').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "zh" | "ja" => w!("M'月'd'日' ddd"),
        "ko" => w!("M'월' d'일' ddd"),
        _ => w!("ddd d MMM"),
    }
}

fn user_locale() -> String {
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    wide_to_string(&buf, n)
}

/// `day` (today if none) written after `picture`, in the user's language.
fn date_picture(day: Option<&SYSTEMTIME>, picture: PCWSTR) -> String {
    let mut buf = [0u16; 64];
    let day = day.map(std::ptr::from_ref);
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), day, picture, Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// Today in the user's long format ("Monday, December 7, 2026"), for the
/// clock's tip.
pub fn long_date() -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// A short date without its year (four digits, or two), wherever the
/// user's format puts it, and without the separator next to it.
pub fn strip_year(date: &str, year: u16) -> String {
    let not_part = |c: char| !c.is_alphanumeric();
    for y in [year.to_string(), format!("{:02}", year % 100)] {
        if let Some(rest) = date.strip_suffix(y.as_str()) {
            return rest.trim_end_matches(not_part).to_string();
        }
        if let Some(rest) = date.strip_prefix(y.as_str()) {
            return rest.trim_start_matches(not_part).to_string();
        }
    }
    date.to_string()
}

/// The text GetTimeFormatEx/GetDateFormatEx wrote (`n` counts the trailing nul).
fn wide_to_string(buf: &[u16], n: i32) -> String {
    let len = usize::try_from(n).unwrap_or(0).saturating_sub(1).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_minute_delay_counts_to_the_top_of_the_minute() {
        assert_eq!(ms_to_next_minute(15, 250), 44_750);
        assert_eq!(ms_to_next_minute(59, 999), 1);
        assert_eq!(ms_to_next_minute(0, 0), 60_000);
    }

    #[test]
    fn the_islands_day_follows_the_chosen_format() {
        assert_eq!(day_text(ClockDate::None), "", "only the time");
        assert_eq!(day_text(ClockDate::Short), date_text());
        let iso = day_text(ClockDate::Iso);
        assert!(iso.len() == 10 && iso.chars().filter(|c| *c == '-').count() == 2, "{iso}");
        let (weekday, day) = (day_text(ClockDate::Weekday), day_text(ClockDate::Day));
        assert!(!weekday.is_empty() && day.starts_with(&weekday) && day.len() > weekday.len(), "{weekday} / {day}");
    }

    #[test]
    fn the_month_comes_first_where_it_is_written_so() {
        let day = SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 19, wDayOfWeek: 6, ..Default::default() };
        let shown = |l| date_picture(Some(&day), day_order(l));
        assert!(shown("zh-CN").starts_with("12月19日 "), "{}", shown("zh-CN"));
        assert!(shown("ja-JP").starts_with("12月19日 "));
        assert!(shown("ko-KR").starts_with("12월 19일 "));
        assert_eq!(shown("en-US"), shown("de-DE"));
        assert!(!shown("en-US").starts_with("12"));
        assert!(!user_locale().is_empty());
    }

    #[test]
    fn short_date_drops_the_year_in_any_order() {
        assert_eq!(strip_year("12/6/2026", 2026), "12/6");
        assert_eq!(strip_year("06-12-2026", 2026), "06-12");
        assert_eq!(strip_year("2026-12-06", 2026), "12-06");
        assert_eq!(strip_year("6.12.26", 2026), "6.12");
    }
}
