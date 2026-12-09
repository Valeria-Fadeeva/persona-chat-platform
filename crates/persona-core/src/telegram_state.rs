// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Персистентное состояние Telegram-адаптера: режимы взаимодействия, ручная пауза
//! владельца, отложенные ответы и кэш msg_id, отправленных ботом.
//!
//! Все запросы к данным человека или чата используют параметризованные привязки `sqlx`.

use sqlx::{Row, sqlite::SqlitePool};

use crate::{
    db::now_iso,
    error::{CoreError, CoreResult},
};

/// Режим взаимодействия, хранящийся в `persons.interaction_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionMode {
    Active,
    ManualPause,
    SoftHold,
    Blocked,
}

impl InteractionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::ManualPause => "manual_pause",
            Self::SoftHold => "soft_hold",
            Self::Blocked => "blocked",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "manual_pause" => Some(Self::ManualPause),
            "soft_hold" => Some(Self::SoftHold),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }
}

/// Строка состояния чата из `telegram_chats`.
#[derive(Debug, Clone)]
pub struct TelegramChatRecord {
    pub chat_id: i64,
    pub person_id: String,
    pub channel_type: String,
    pub username: Option<String>,
    pub last_bot_msg_id: Option<i64>,
    pub pending_after_pause: bool,
    pub updated_at: String,
}

fn map_chat(row: &sqlx::sqlite::SqliteRow) -> CoreResult<TelegramChatRecord> {
    let pending: i64 = row.try_get("pending_after_pause")?;
    Ok(TelegramChatRecord {
        chat_id: row.try_get("chat_id")?,
        person_id: row.try_get("person_id")?,
        channel_type: row.try_get("channel_type")?,
        username: row.try_get("username")?,
        last_bot_msg_id: row.try_get("last_bot_msg_id")?,
        pending_after_pause: pending != 0,
        updated_at: row.try_get("updated_at")?,
    })
}

/// Прочитать текущий режим взаимодействия человека.
pub async fn get_interaction_mode(
    pool: &SqlitePool,
    person_id: &str,
) -> CoreResult<InteractionMode> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT interaction_mode FROM persons WHERE id = ?1")
            .bind(person_id)
            .fetch_optional(pool)
            .await?;
    raw.and_then(|value| InteractionMode::parse(&value))
        .ok_or_else(|| {
            CoreError::IdentityLink(format!(
                "неизвестный interaction_mode для person {person_id}"
            ))
        })
}

/// Установить режим взаимодействия и (при необходимости) время окончания ручной паузы.
pub async fn set_interaction_mode(
    pool: &SqlitePool,
    person_id: &str,
    mode: InteractionMode,
    manual_pause_until: Option<i64>,
) -> CoreResult<()> {
    sqlx::query(
        "UPDATE persons SET interaction_mode = ?2, manual_pause_until = ?3, updated_at = ?4 \
         WHERE id = ?1",
    )
    .bind(person_id)
    .bind(mode.as_str())
    .bind(manual_pause_until)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

/// Истина, если ручная пауза владельца ещё действует в момент `now_ts`.
pub async fn is_manually_paused(
    pool: &SqlitePool,
    person_id: &str,
    now_ts: i64,
) -> CoreResult<bool> {
    let until: Option<i64> =
        sqlx::query_scalar("SELECT manual_pause_until FROM persons WHERE id = ?1")
            .bind(person_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    Ok(until.is_some_and(|ts| ts > now_ts))
}

/// Абсолютный `manual_pause_until` владельца, если пауза задана.
pub async fn manual_pause_until(pool: &SqlitePool, person_id: &str) -> CoreResult<Option<i64>> {
    let until: Option<i64> =
        sqlx::query_scalar("SELECT manual_pause_until FROM persons WHERE id = ?1")
            .bind(person_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    Ok(until)
}

/// Создать или обновить привязку Telegram-чата к канонической личности.
pub async fn upsert_telegram_chat(
    pool: &SqlitePool,
    chat_id: i64,
    person_id: &str,
    channel_type: &str,
    username: Option<&str>,
) -> CoreResult<()> {
    sqlx::query(
        "INSERT INTO telegram_chats \
         (chat_id, person_id, channel_type, username, last_bot_msg_id, pending_after_pause, updated_at) \
         VALUES (?1, ?2, ?3, ?4, NULL, 0, ?5) \
         ON CONFLICT(chat_id) DO UPDATE SET \
         person_id = excluded.person_id, \
         channel_type = excluded.channel_type, \
         username = excluded.username, \
         updated_at = excluded.updated_at",
    )
    .bind(chat_id)
    .bind(person_id)
    .bind(channel_type)
    .bind(username)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

/// Запомнить msg_id последнего сообщения, отправленного ботом в этот чат.
pub async fn set_bot_message_id(pool: &SqlitePool, chat_id: i64, msg_id: i64) -> CoreResult<()> {
    sqlx::query(
        "UPDATE telegram_chats SET last_bot_msg_id = ?2, updated_at = ?3 WHERE chat_id = ?1",
    )
    .bind(chat_id)
    .bind(msg_id)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

/// Отметить, что после снятия ручной паузы нужно отправить отложенный ответ.
pub async fn set_pending_after_pause(
    pool: &SqlitePool,
    chat_id: i64,
    pending: bool,
) -> CoreResult<()> {
    sqlx::query(
        "UPDATE telegram_chats SET pending_after_pause = ?2, updated_at = ?3 WHERE chat_id = ?1",
    )
    .bind(chat_id)
    .bind(i64::from(pending))
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

/// Прочитать состояние чата по его Bot API `chat_id`.
pub async fn get_telegram_chat(
    pool: &SqlitePool,
    chat_id: i64,
) -> CoreResult<Option<TelegramChatRecord>> {
    let row = sqlx::query(
        "SELECT chat_id, person_id, channel_type, username, last_bot_msg_id, \
         pending_after_pause, updated_at FROM telegram_chats WHERE chat_id = ?1",
    )
    .bind(chat_id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(map_chat).transpose()
}

/// Чаты с отложенным ответом, у которых ручная пауза уже истекла.
pub async fn due_pending_chats(
    pool: &SqlitePool,
    now_ts: i64,
) -> CoreResult<Vec<TelegramChatRecord>> {
    let rows = sqlx::query(
        "SELECT c.chat_id, c.person_id, c.channel_type, c.username, c.last_bot_msg_id, \
         c.pending_after_pause, c.updated_at \
         FROM telegram_chats c JOIN persons p ON p.id = c.person_id \
         WHERE c.pending_after_pause = 1 \
         AND (p.manual_pause_until IS NULL OR p.manual_pause_until < ?1)",
    )
    .bind(now_ts)
    .fetch_all(pool)
    .await?;
    rows.iter().map(map_chat).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    async fn test_pool() -> SqlitePool {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .expect("parse memory url")
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("open memory db");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("run migrations");
        sqlx::query("INSERT INTO persons (id, created_at, updated_at) VALUES (?1, ?2, ?2)")
            .bind("person-1")
            .bind(now_iso())
            .execute(&pool)
            .await
            .expect("insert person");
        pool
    }

    #[test]
    fn interaction_mode_roundtrip() {
        for mode in [
            InteractionMode::Active,
            InteractionMode::ManualPause,
            InteractionMode::SoftHold,
            InteractionMode::Blocked,
        ] {
            assert_eq!(InteractionMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(InteractionMode::parse("unknown"), None);
    }

    #[tokio::test]
    async fn manual_pause_and_pending_are_scoped_to_chat() {
        let pool = test_pool().await;
        set_interaction_mode(&pool, "person-1", InteractionMode::ManualPause, Some(200))
            .await
            .expect("set pause");
        assert!(
            is_manually_paused(&pool, "person-1", 100)
                .await
                .expect("check pause")
        );
        assert!(
            !is_manually_paused(&pool, "person-1", 201)
                .await
                .expect("check expired")
        );

        upsert_telegram_chat(&pool, 42, "person-1", "private", Some("alice"))
            .await
            .expect("upsert chat");
        set_bot_message_id(&pool, 42, 77).await.expect("set msg id");
        set_pending_after_pause(&pool, 42, true)
            .await
            .expect("set pending");

        let chat = get_telegram_chat(&pool, 42)
            .await
            .expect("get chat")
            .expect("chat exists");
        assert_eq!(chat.person_id, "person-1");
        assert_eq!(chat.last_bot_msg_id, Some(77));
        assert!(chat.pending_after_pause);
        assert!(
            get_telegram_chat(&pool, 43)
                .await
                .expect("get missing")
                .is_none()
        );

        let due = due_pending_chats(&pool, 200).await.expect("due chats");
        assert!(due.is_empty());
        let due = due_pending_chats(&pool, 201).await.expect("due chats");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].chat_id, 42);
    }
}
