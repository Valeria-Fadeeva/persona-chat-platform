// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Кэшируемый контекст локального времени (`{{current_time}}`).
//! Округляет время вниз до кратного `time_cache_bucket_minutes`, чтобы системный
//! промпт оставался побайтово стабильным внутри окна для `--cache-prompt`.

use chrono::{DateTime, Datelike, Offset, Timelike, Utc, Weekday};
use chrono_tz::Tz;

use crate::{config::PersonaConfig, error::CoreResult};

fn russian_weekday(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "понедельник",
        Weekday::Tue => "вторник",
        Weekday::Wed => "среда",
        Weekday::Thu => "четверг",
        Weekday::Fri => "пятница",
        Weekday::Sat => "суббота",
        Weekday::Sun => "воскресенье",
    }
}

fn russian_month_genitive(month: u32) -> &'static str {
    match month {
        1 => "января",
        2 => "февраля",
        3 => "марта",
        4 => "апреля",
        5 => "мая",
        6 => "июня",
        7 => "июля",
        8 => "августа",
        9 => "сентября",
        10 => "октября",
        11 => "ноября",
        12 => "декабря",
        _ => "месяца",
    }
}

fn time_of_day_ru(hour: u32) -> &'static str {
    match hour {
        0..=4 => "ночь",
        5..=11 => "утро",
        12..=17 => "день",
        _ => "вечер",
    }
}

/// Сформировать стабильную строку локального времени с округлением вниз по бакету.
pub fn format_bucketed_time(
    now_utc: DateTime<Utc>,
    tz: Tz,
    location_label: &str,
    bucket_minutes: u32,
) -> String {
    let local = now_utc.with_timezone(&tz);
    let bucket = bucket_minutes.max(1);
    let floored_minute = (local.minute() / bucket) * bucket;

    let weekday = russian_weekday(local.weekday());
    let day = local.day();
    let month = russian_month_genitive(local.month());
    let year = local.year();
    let hour = local.hour();
    let tod = time_of_day_ru(hour);

    let offset_secs = local.offset().fix().local_minus_utc();
    let offset_hours = offset_secs / 3600;
    let sign = if offset_hours >= 0 { "+" } else { "" };

    format!(
        "{weekday}, {day} {month} {year} г., {hour:02}:{floored_minute:02} ({tod}, {location_label}, UTC{sign}{offset_hours})"
    )
}

pub fn current_time_prompt_value(cfg: &PersonaConfig) -> CoreResult<String> {
    let tz = cfg.parsed_timezone()?;
    Ok(format_bucketed_time(
        Utc::now(),
        tz,
        &cfg.location_label,
        cfg.time_cache_bucket_minutes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn buckets_time_down_and_formats_russian_string() {
        let tz: Tz = "Asia/Yekaterinburg".parse().unwrap();
        // 08:17:42 UTC == 13:17:42 UTC+5 (понедельник, 30 ноября 2026)
        let dt = Utc.with_ymd_and_hms(2026, 11, 30, 8, 17, 42).unwrap();
        let formatted = format_bucketed_time(dt, tz, "Екатеринбург", 10);
        assert_eq!(
            formatted,
            "понедельник, 30 ноября 2026 г., 13:10 (день, Екатеринбург, UTC+5)"
        );
    }
}
