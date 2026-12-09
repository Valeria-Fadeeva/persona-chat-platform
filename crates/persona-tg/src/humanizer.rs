// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Гуманизатор поведения в Telegram: проверка ночного окна сна (`sleep_start_hour..sleep_end_hour`),
//! пауза перед прочтением и проброс `OutgoingBubble` в MTProto-клиент.

use std::time::Duration;

use chrono::{DateTime, Timelike, Utc};
use chrono_tz::Tz;
use rand::RngExt;

/// Проверить, попадает ли текущий локальный час в окно ночного сна персоны.
pub fn is_sleep_time(
    now_utc: DateTime<Utc>,
    tz: Tz,
    sleep_start_hour: u32,
    sleep_end_hour: u32,
) -> bool {
    let hour = now_utc.with_timezone(&tz).hour();
    if sleep_start_hour == sleep_end_hour {
        return false;
    }
    if sleep_start_hour < sleep_end_hour {
        hour >= sleep_start_hour && hour < sleep_end_hour
    } else {
        // Переход через полночь (например, 01:00..08:00 или 23:00..07:00)
        hour >= sleep_start_hour || hour < sleep_end_hour
    }
}

/// Ближайшее окончание окна сна в UTC. `sleep_start_hour == sleep_end_hour` означает «без окна».
pub fn next_sleep_end(now_utc: DateTime<Utc>, tz: Tz, sleep_end_hour: u32) -> DateTime<Utc> {
    use chrono::{Duration, TimeZone};

    let local = now_utc.with_timezone(&tz);
    for day_offset in 0..=1 {
        let Some(date) = local
            .date_naive()
            .checked_add_signed(Duration::days(day_offset))
        else {
            continue;
        };
        let Some(time) = date.and_hms_opt(sleep_end_hour, 0, 0) else {
            continue;
        };
        if let Some(local_end) = tz.from_local_datetime(&time).single() {
            let end_utc = local_end.with_timezone(&Utc);
            if end_utc > now_utc {
                return end_utc;
            }
        }
    }
    now_utc + Duration::hours(1)
}

/// Естественная пауза перед тем, как открыть чат и начать печатать (1.2–3.5 сек).
pub fn read_reaction_delay() -> Duration {
    let mut rng = rand::rng();
    let ms = rng.random_range(1200..=3500u64);
    Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn detects_sleep_window_across_midnight_and_morning() {
        let tz: Tz = "Asia/Yekaterinburg".parse().unwrap();
        // 22:00 UTC == 03:00 ночи в Екатеринбурге (UTC+5)
        let night_dt = Utc.with_ymd_and_hms(2026, 11, 30, 22, 0, 0).unwrap();
        assert!(is_sleep_time(night_dt, tz, 1, 8));

        // 08:00 UTC == 13:00 дня в Екатеринбурге
        let day_dt = Utc.with_ymd_and_hms(2026, 11, 30, 8, 0, 0).unwrap();
        assert!(!is_sleep_time(day_dt, tz, 1, 8));
    }

    #[test]
    fn next_sleep_end_is_local_morning_and_after_now() {
        let tz: Tz = "Asia/Yekaterinburg".parse().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 30, 22, 0, 0).unwrap();
        let end = next_sleep_end(now, tz, 8);
        assert!(end > now);
        assert_eq!(end.with_timezone(&tz).hour(), 8);
    }
}
