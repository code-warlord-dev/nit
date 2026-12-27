//! Форматирование дат, чисел и текста для человекочитаемого вывода.

use chrono::{DateTime, Datelike, Local, Timelike, Utc};

const MONTHS_FULL: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];

const MONTHS_SHORT: [&str; 12] = [
    "янв", "фев", "мар", "апр", "май", "июн", "июл", "авг", "сен", "окт", "ноя", "дек",
];

/// «27 декабря 2026, 15:42» в локальном времени.
pub fn format_full(dt: &DateTime<Utc>) -> String {
    let local = dt.with_timezone(&Local);
    format!(
        "{} {} {}, {:02}:{:02}",
        local.day(),
        MONTHS_FULL[(local.month() as usize).saturating_sub(1)],
        local.year(),
        local.hour(),
        local.minute()
    )
}

/// «27 декабря 2026» в локальном времени.
pub fn format_date(dt: &DateTime<Utc>) -> String {
    let local = dt.with_timezone(&Local);
    format!(
        "{} {} {}",
        local.day(),
        MONTHS_FULL[(local.month() as usize).saturating_sub(1)],
        local.year()
    )
}

/// «27 дек, 15:42»; для другого года — «27 дек 2025, 15:42».
pub fn format_short(dt: &DateTime<Utc>, now: &DateTime<Utc>) -> String {
    let local = dt.with_timezone(&Local);
    let now_local = now.with_timezone(&Local);
    let month = MONTHS_SHORT[(local.month() as usize).saturating_sub(1)];
    if local.year() == now_local.year() {
        format!(
            "{} {}, {:02}:{:02}",
            local.day(),
            month,
            local.hour(),
            local.minute()
        )
    } else {
        format!(
            "{} {} {}, {:02}:{:02}",
            local.day(),
            month,
            local.year(),
            local.hour(),
            local.minute()
        )
    }
}

/// «1 заметка», «2 заметки», «5 заметок».
pub fn plural_ru(n: i64, one: &str, few: &str, many: &str) -> String {
    let abs = n.abs();
    let form = if (11..=14).contains(&(abs % 100)) {
        many
    } else {
        match abs % 10 {
            1 => one,
            2..=4 => few,
            _ => many,
        }
    };
    format!("{n} {form}")
}

/// Число слов в тексте.
pub fn words_count(text: &str) -> i64 {
    text.split_whitespace().count() as i64
}

/// Схлопнуть все пробелы и переводы строк в один пробел.
pub fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Обрезать строку до `max` символов (с многоточием).
pub fn truncate_chars(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let mut chars = s.chars();
    let mut out = String::new();
    for _ in 0..max {
        match chars.next() {
            Some(c) => out.push(c),
            None => return out,
        }
    }
    if chars.next().is_some() {
        // Убираем последний символ и ставим многоточие.
        let mut shortened: String = out.chars().collect();
        shortened.pop();
        shortened.push('…');
        shortened
    } else {
        out
    }
}

/// Обрезать и дополнить пробелами справа до `width` символов.
pub fn fit_left(s: &str, width: usize) -> String {
    let t = truncate_chars(s, width);
    let len = t.chars().count();
    if len >= width {
        t
    } else {
        let mut out = t;
        out.extend(std::iter::repeat_n(' ', width - len));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals() {
        assert_eq!(plural_ru(1, "заметка", "заметки", "заметок"), "1 заметка");
        assert_eq!(plural_ru(2, "заметка", "заметки", "заметок"), "2 заметки");
        assert_eq!(plural_ru(5, "заметка", "заметки", "заметок"), "5 заметок");
        assert_eq!(plural_ru(11, "заметка", "заметки", "заметок"), "11 заметок");
        assert_eq!(plural_ru(21, "заметка", "заметки", "заметок"), "21 заметка");
        assert_eq!(
            plural_ru(112, "заметка", "заметки", "заметок"),
            "112 заметок"
        );
        assert_eq!(plural_ru(0, "заметка", "заметки", "заметок"), "0 заметок");
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate_chars("привет", 10), "привет");
        assert_eq!(truncate_chars("привет", 6), "привет");
        assert_eq!(truncate_chars("привет", 5), "прив…");
        assert_eq!(truncate_chars("привет", 1), "…");
        assert_eq!(truncate_chars("привет", 0), "");
    }

    #[test]
    fn fitting() {
        assert_eq!(fit_left("мысль", 8), "мысль   ");
        assert_eq!(fit_left("решение", 8), "решение ");
        assert_eq!(fit_left("оченьдлинное", 5), "очен…");
    }

    #[test]
    fn collapse() {
        assert_eq!(collapse_ws("  а   б\nв  "), "а б в");
    }
}
