// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! SPEC_9: общая для обоих контуров логика SQLite-очереди.
//!
//! Классификация ожидания выполняется один раз на приёме сообщения; результат пишется
//! в `tg_message_queue`. Диспетчер читает уже готовое решение и не хранит состояние в RAM.

use anyhow::Context;
use chrono::{DateTime, Utc};
use persona_core::{
    config::AppConfig,
    db,
    orchestrator::OutgoingBubble,
    telegram_state,
    tg_queue::{self, IncomingMessage, QueueChannel, QueueStatus, QueuedMessage, WaitReason},
};
use persona_security::input_guard::{GuardVerdict, inspect_user_input};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqlitePool;

use crate::{
    debouncer::{MergedTgBatch, TgChatType},
    humanizer::{is_sleep_time, next_sleep_end},
};

/// Один пузырь ответа, сохранённый в `planned_reply_json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedBubble {
    pub text: String,
    pub typing_ms: u64,
    pub reply_to_external_id: Option<i64>,
}

/// Решение о статусе и времени готовности входящего сообщения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitDecision {
    pub status: QueueStatus,
    pub wait_reason: WaitReason,
    pub respond_after: i64,
}

/// Сохранить запланированные пузыри в формате, который переживёт рестарт процесса.
pub fn encode_planned_reply(
    bubbles: Vec<OutgoingBubble>,
    reply_to_external_id: Option<i64>,
) -> anyhow::Result<String> {
    let planned = bubbles
        .into_iter()
        .enumerate()
        .map(|(index, bubble)| PlannedBubble {
            text: bubble.text,
            typing_ms: u64::try_from(bubble.typing_duration.as_millis()).unwrap_or(u64::MAX),
            reply_to_external_id: if index == 0 {
                reply_to_external_id
            } else {
                None
            },
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&planned).context("сериализация запланированного ответа")
}

/// Прочитать запланированные пузыри из SQLite.
pub fn decode_planned_reply(json: &str) -> anyhow::Result<Vec<PlannedBubble>> {
    serde_json::from_str(json).context("разбор planned_reply_json")
}

/// Собрать `MergedTgBatch` из всей пачки чата в хронологическом порядке.
pub fn queued_to_batch(rows: &[QueuedMessage]) -> anyhow::Result<MergedTgBatch> {
    let first = rows.first().context("пустая пачка tg_message_queue")?;
    let last = rows.last().context("пустая пачка tg_message_queue")?;
    let combined_text = rows
        .iter()
        .map(|row| row.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let timestamp = DateTime::parse_from_rfc3339(&last.received_at)
        .with_context(|| format!("некорректная дата в очереди: {}", last.received_at))?
        .with_timezone(&Utc);
    Ok(MergedTgBatch {
        tg_user_id: first.tg_user_id.clone(),
        tg_username: last
            .tg_username
            .clone()
            .or_else(|| first.tg_username.clone()),
        chat_id: first.chat_id,
        channel_type: match first.chat_type.as_str() {
            "group" => TgChatType::Group,
            "channel" => TgChatType::Channel,
            _ => TgChatType::Private,
        },
        display_name: last
            .display_name
            .clone()
            .or_else(|| first.display_name.clone()),
        last_external_msg_id: last.external_msg_id,
        reply_to_external_id: rows.iter().find_map(|row| row.reply_to_external_id),
        combined_text,
        timestamp,
    })
}

/// Классифицировать входящее сообщение до записи в SQLite.
///
/// Порядок проверок фиксирован: бан → граница доверия (`InputGuard` и `trust_score`),
/// ручная пауза владельцы → ночное окно → обычный дебаунс.
pub async fn classify_incoming(
    cfg: &AppConfig,
    pool: &SqlitePool,
    chat_id: i64,
    tg_user_id: &str,
    text: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<WaitDecision> {
    let (trust_score, is_banned) = db::telegram_user_trust(pool, tg_user_id).await?;
    if is_banned {
        return Ok(WaitDecision {
            status: QueueStatus::Ignored,
            wait_reason: WaitReason::BoundaryCooldown,
            respond_after: now.timestamp(),
        });
    }

    let guard_rejected = matches!(
        inspect_user_input(text, cfg.server.max_message_chars),
        GuardVerdict::Reject { .. }
    );
    if guard_rejected || trust_score < 70 {
        return Ok(WaitDecision {
            status: QueueStatus::Pending,
            wait_reason: WaitReason::BoundaryCooldown,
            respond_after: now.timestamp().saturating_add(
                i64::try_from(cfg.telegram.boundary_cooldown_secs).unwrap_or(i64::MAX),
            ),
        });
    }

    if let Some(chat) = telegram_state::get_telegram_chat(pool, chat_id).await?
        && let Some(until) = telegram_state::manual_pause_until(pool, &chat.person_id).await?
        && until > now.timestamp()
    {
        return Ok(WaitDecision {
            status: QueueStatus::Pending,
            wait_reason: WaitReason::OwnerIntervention,
            respond_after: until,
        });
    }

    let tz = cfg.persona.parsed_timezone()?;
    if is_sleep_time(
        now,
        tz,
        cfg.telegram.sleep_start_hour,
        cfg.telegram.sleep_end_hour,
    ) {
        let mut rng = rand::rng();
        let jitter = rng.random_range(300..=1200i64);
        return Ok(WaitDecision {
            status: QueueStatus::Pending,
            wait_reason: WaitReason::SleepWindow,
            respond_after: next_sleep_end(now, tz, cfg.telegram.sleep_end_hour)
                .timestamp()
                .saturating_add(jitter),
        });
    }

    let lo = cfg.telegram.debounce_min_secs.max(1);
    let hi = cfg.telegram.debounce_max_secs.max(lo);
    let mut rng = rand::rng();
    let debounce = rng.random_range(lo..=hi);
    Ok(WaitDecision {
        status: QueueStatus::Pending,
        wait_reason: WaitReason::ActiveDialog,
        respond_after: now
            .timestamp()
            .saturating_add(i64::try_from(debounce).unwrap_or(i64::MAX)),
    })
}

/// Записать сообщение в очередь с уже принятым решением об ожидании.
#[allow(clippy::too_many_arguments)]
pub async fn enqueue(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
    chat_type: &str,
    tg_user_id: &str,
    tg_username: Option<&str>,
    display_name: Option<&str>,
    external_msg_id: i64,
    reply_to_external_id: Option<i64>,
    text: &str,
    decision: WaitDecision,
    now: DateTime<Utc>,
) -> anyhow::Result<bool> {
    let received_at = now.to_rfc3339();
    let inserted = tg_queue::enqueue_incoming(
        pool,
        IncomingMessage {
            channel,
            chat_id,
            chat_type,
            tg_user_id,
            tg_username,
            display_name,
            external_msg_id,
            reply_to_external_id,
            text,
            status: decision.status,
            wait_reason: decision.wait_reason,
            respond_after: decision.respond_after,
            received_at: &received_at,
        },
    )
    .await?;
    if decision.wait_reason == WaitReason::OwnerIntervention {
        telegram_state::set_pending_after_pause(pool, chat_id, true).await?;
    }
    Ok(inserted)
}

/// Все ожидающие реплики чата помечаются `owner_override`, когда владелица ответила сама.
pub async fn mark_owner_takeover(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
) -> anyhow::Result<()> {
    let ids = tg_queue::pending_ids_for_chat(pool, channel, chat_id).await?;
    tg_queue::mark_batch_skipped(pool, &ids, "owner_override").await?;
    telegram_state::set_pending_after_pause(pool, chat_id, false).await?;
    Ok(())
}

/// Экспоненциальная задержка повтора после сетевой ошибки (до 32 секунд).
pub fn retry_respond_after(retry_count: i32, now_ts: i64) -> i64 {
    let shift = retry_count.clamp(0, 4) as u32;
    now_ts.saturating_add(2i64 << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planned_reply_roundtrip_keeps_first_reply_target_only() {
        let bubble = OutgoingBubble {
            message_id: 1,
            text: "привет".into(),
            reply_to_message_id: Some(99),
            typing_duration: std::time::Duration::from_millis(1200),
        };
        let json = encode_planned_reply(vec![bubble.clone(), bubble], Some(77))
            .expect("encode planned reply");
        let decoded = decode_planned_reply(&json).expect("decode planned reply");
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].text, "привет");
        assert_eq!(decoded[0].typing_ms, 1200);
        assert_eq!(decoded[0].reply_to_external_id, Some(77));
        assert_eq!(decoded[1].reply_to_external_id, None);
    }

    #[test]
    fn retry_backoff_is_bounded() {
        assert_eq!(retry_respond_after(0, 100), 102);
        assert_eq!(retry_respond_after(9, 100), 132);
    }
}
