// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Фоновый планировщик проактивных напоминаний (`calendar_events`):
//! проверяет тихое дневное окно (10:00–21:00 по таймзоне собеседника), ручную паузу
//! владельца, интервал тишины после последнего сообщения (4 часа) и осознанное молчание `[[NO_REPLY]]`.

use chrono::{DateTime, Duration, NaiveTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use persona_core::{
    config::AppConfig,
    dav_export::{
        fetch_due_calendar_events, get_or_build_contact_card, reschedule_calendar_event,
        set_calendar_event_status,
    },
    db::{ChannelKind, NewMessage, fetch_recent_messages, get_person, insert_message},
    orchestrator::ChatOrchestrator,
    telegram_state::{InteractionMode, get_interaction_mode, is_manually_paused},
};
use sqlx::{Row, sqlite::SqlitePool};
use tracing::{info, warn};

const QUIET_WINDOW_START_HOUR: u32 = 10;
const QUIET_WINDOW_END_HOUR: u32 = 21;
const MIN_SILENCE_AFTER_LAST_MSG_SECS: i64 = 4 * 3600;

/// Вычислить ближайшее разрешённое время отправки в окне `10:00..21:00` локального времени.
pub fn next_allowed_window_ts(now_utc: DateTime<Utc>, tz: Tz) -> Option<i64> {
    let local = now_utc.with_timezone(&tz);
    let hour = local.hour();
    if (QUIET_WINDOW_START_HOUR..QUIET_WINDOW_END_HOUR).contains(&hour) {
        return None;
    }

    let target_date = if hour >= QUIET_WINDOW_END_HOUR {
        local.date_naive() + Duration::days(1)
    } else {
        local.date_naive()
    };
    let target_time = NaiveTime::from_hms_opt(QUIET_WINDOW_START_HOUR, 30, 0)?;
    let naive_dt = target_date.and_time(target_time);
    tz.from_local_datetime(&naive_dt)
        .earliest()
        .map(|dt| dt.timestamp())
}

/// Подготовить текст проактивного пинга для наступивших событий календаря (`chat_id`, `text`).
pub async fn collect_due_proactive_messages(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
) -> anyhow::Result<Vec<(i64, String)>> {
    let pool: &SqlitePool = &orchestrator.pool;
    let now_utc = Utc::now();
    let now_ts = now_utc.timestamp();
    let due_events = fetch_due_calendar_events(pool, now_ts, 10).await?;
    let mut ready_messages = Vec::new();

    for event in due_events {
        let Some(ref person_id) = event.person_id else {
            set_calendar_event_status(pool, &event.id, "skipped").await?;
            continue;
        };

        let mode = get_interaction_mode(pool, person_id)
            .await
            .unwrap_or(InteractionMode::Active);
        if mode == InteractionMode::Blocked {
            set_calendar_event_status(pool, &event.id, "cancelled").await?;
            continue;
        }

        if is_manually_paused(pool, person_id, now_ts).await? {
            reschedule_calendar_event(pool, &event.id, now_ts + 900).await?;
            continue;
        }

        let card = get_or_build_contact_card(pool, person_id, &cfg.persona.timezone).await?;
        let tz: Tz = card
            .timezone
            .parse::<Tz>()
            .unwrap_or_else(|_| cfg.persona.parsed_timezone().unwrap_or(chrono_tz::UTC));

        if let Some(next_ts) = next_allowed_window_ts(now_utc, tz) {
            reschedule_calendar_event(pool, &event.id, next_ts).await?;
            continue;
        }

        let recent = fetch_recent_messages(pool, person_id, 1).await?;
        if let Some(last_msg) = recent.first()
            && let Ok(last_dt) = DateTime::parse_from_rfc3339(&last_msg.created_at)
            && (now_ts - last_dt.timestamp()) < MIN_SILENCE_AFTER_LAST_MSG_SECS
        {
            reschedule_calendar_event(pool, &event.id, now_ts + 3600).await?;
            continue;
        }

        let chat_row = sqlx::query(
                "SELECT chat_id FROM telegram_chats WHERE person_id = ?1 ORDER BY updated_at DESC LIMIT 1",
            )
            .bind(person_id)
            .fetch_optional(pool)
            .await?;

        let Some(row) = chat_row else {
            set_calendar_event_status(pool, &event.id, "skipped").await?;
            continue;
        };
        let chat_id: i64 = row.try_get("chat_id")?;

        let person = get_person(pool, person_id).await?;
        let hint = event
            .context_hint
            .as_deref()
            .unwrap_or(event.title.as_str());
        let mode_note = if mode == InteractionMode::SoftHold {
            "Режим общения: сдержанно-дружелюбный, без навязчивости и глубокой вовлечённости."
        } else {
            "Режим общения: тёплый, внимательный и естественный."
        };

        let sys_prompt = format!(
            "Ты — {}, {}. Напиши короткое естественное сообщение в Telegram (1–2 предложения) собеседнику, \
чтобы поинтересоваться темой: «{}». {}\n{}\n\
Если писать неуместно — верни строго [[NO_REPLY]].",
            cfg.persona.name,
            cfg.persona.bio,
            hint,
            person.detected_gender.prompt_instruction(),
            mode_note
        );

        let reply = match orchestrator
            .llm
            .generate_summary_text(person_id, &sys_prompt, "Сформируй сообщение-напоминание.")
            .await
        {
            Ok(text) => text.trim().to_string(),
            Err(err) => {
                warn!("scheduler: ошибка генерации пинга для {}: {err}", event.id);
                continue;
            }
        };

        if reply.is_empty() || reply.starts_with("[[NO_REPLY]]") {
            info!("scheduler: осознанное молчание для события {}", event.id);
            set_calendar_event_status(pool, &event.id, "skipped").await?;
            continue;
        }

        let user_id: String = sqlx::query_scalar(
            "SELECT id FROM users WHERE person_id = ?1 AND channel = 'telegram' LIMIT 1",
        )
        .bind(person_id)
        .fetch_one(pool)
        .await?;

        insert_message(
            pool,
            &NewMessage {
                person_id,
                user_id: &user_id,
                session_id: None,
                channel: ChannelKind::Telegram,
                external_msg_id: None,
                reply_to_message_id: None,
                role: "assistant",
                content: &reply,
                raw_llm_output: Some(&reply),
                reasoning_trace: None,
                reasoning_mode: None,
                latency_ms: None,
                tokens_out: None,
                owner_override: false,
            },
        )
        .await?;

        set_calendar_event_status(pool, &event.id, "triggered").await?;
        ready_messages.push((chat_id, reply));
    }

    Ok(ready_messages)
}
