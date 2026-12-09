// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! SPEC_9: персистентная машина состояний сообщений Telegram (`tg_message_queue`).
//!
//! Модуль не знает о Telegram-клиентах: он только атомарно меняет статусы в SQLite.
//! Оба контура (`mtproto` и `bot_api`) используют одну и ту же таблицу и один и тот же
//! набор переходов, поэтому рестарт процесса не теряет накопленную пачку.

use sqlx::{QueryBuilder, Row, sqlite::SqlitePool};

use crate::{db::now_iso, error::CoreResult};

/// Канал Telegram, в котором принято или отправлено сообщение.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueChannel {
    Mtproto,
    BotApi,
}

impl QueueChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mtproto => "mtproto",
            Self::BotApi => "bot_api",
        }
    }
}

/// Жизненный цикл записи очереди.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueStatus {
    Pending,
    Processing,
    Sending,
    Sent,
    Skipped,
    Ignored,
}

impl QueueStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Processing => "processing",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Skipped => "skipped",
            Self::Ignored => "ignored",
        }
    }
}

/// Причина, по которой ответ ещё не отправлен (или отправлен не будет).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    ActiveDialog,
    SleepWindow,
    OwnerIntervention,
    BoundaryCooldown,
    NetworkRetry,
}

impl WaitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActiveDialog => "active_dialog",
            Self::SleepWindow => "sleep_window",
            Self::OwnerIntervention => "owner_intervention",
            Self::BoundaryCooldown => "boundary_cooldown",
            Self::NetworkRetry => "network_retry",
        }
    }
}

/// Строка очереди, возвращаемая диспетчеру.
#[derive(Debug, Clone)]
pub struct QueuedMessage {
    pub id: i64,
    pub channel: QueueChannel,
    pub chat_id: i64,
    pub chat_type: String,
    pub tg_user_id: String,
    pub tg_username: Option<String>,
    pub display_name: Option<String>,
    pub external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub text: String,
    pub status: QueueStatus,
    pub wait_reason: WaitReason,
    pub respond_after: i64,
    pub retry_count: i32,
    pub planned_reply_json: Option<String>,
    pub sent_external_msg_id: Option<i64>,
    pub skip_reason: Option<String>,
    pub received_at: String,
    pub updated_at: String,
    pub sent_at: Option<String>,
}

/// Входящее сообщение для [`enqueue_incoming`].
#[derive(Debug, Clone)]
pub struct IncomingMessage<'a> {
    pub channel: QueueChannel,
    pub chat_id: i64,
    pub chat_type: &'a str,
    pub tg_user_id: &'a str,
    pub tg_username: Option<&'a str>,
    pub display_name: Option<&'a str>,
    pub external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub text: &'a str,
    pub status: QueueStatus,
    pub wait_reason: WaitReason,
    pub respond_after: i64,
    pub received_at: &'a str,
}

fn map_row(row: &sqlx::sqlite::SqliteRow) -> CoreResult<QueuedMessage> {
    let channel = match row.try_get::<String, _>("channel")?.as_str() {
        "mtproto" => QueueChannel::Mtproto,
        "bot_api" => QueueChannel::BotApi,
        other => {
            return Err(crate::error::CoreError::Storage(format!(
                "неизвестный channel: {other}"
            )));
        }
    };
    let status = match row.try_get::<String, _>("status")?.as_str() {
        "pending" => QueueStatus::Pending,
        "processing" => QueueStatus::Processing,
        "sending" => QueueStatus::Sending,
        "sent" => QueueStatus::Sent,
        "skipped" => QueueStatus::Skipped,
        "ignored" => QueueStatus::Ignored,
        other => {
            return Err(crate::error::CoreError::Storage(format!(
                "неизвестный status: {other}"
            )));
        }
    };
    let wait_reason = match row.try_get::<String, _>("wait_reason")?.as_str() {
        "active_dialog" => WaitReason::ActiveDialog,
        "sleep_window" => WaitReason::SleepWindow,
        "owner_intervention" => WaitReason::OwnerIntervention,
        "boundary_cooldown" => WaitReason::BoundaryCooldown,
        "network_retry" => WaitReason::NetworkRetry,
        other => {
            return Err(crate::error::CoreError::Storage(format!(
                "неизвестный wait_reason: {other}"
            )));
        }
    };
    Ok(QueuedMessage {
        id: row.try_get("id")?,
        channel,
        chat_id: row.try_get("chat_id")?,
        chat_type: row.try_get("chat_type")?,
        tg_user_id: row.try_get("tg_user_id")?,
        tg_username: row.try_get("tg_username")?,
        display_name: row.try_get("display_name")?,
        external_msg_id: row.try_get("external_msg_id")?,
        reply_to_external_id: row.try_get("reply_to_external_id")?,
        text: row.try_get("text")?,
        status,
        wait_reason,
        respond_after: row.try_get("respond_after")?,
        retry_count: row.try_get("retry_count")?,
        planned_reply_json: row.try_get("planned_reply_json")?,
        sent_external_msg_id: row.try_get("sent_external_msg_id")?,
        skip_reason: row.try_get("skip_reason")?,
        received_at: row.try_get("received_at")?,
        updated_at: row.try_get("updated_at")?,
        sent_at: row.try_get("sent_at")?,
    })
}

/// Идемпотентно вставить входящее сообщение и сдвинуть `respond_after` всей пачки.
///
/// Возвращает `true`, если строка действительно была вставлена (повторный `catch_up`
/// по тому же `external_msg_id` возвращает `false`, но всё равно сдвигает пачку).
pub async fn enqueue_incoming(pool: &SqlitePool, msg: IncomingMessage<'_>) -> CoreResult<bool> {
    let now = now_iso();
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO tg_message_queue \
         (channel, chat_id, chat_type, tg_user_id, tg_username, display_name, \
          external_msg_id, reply_to_external_id, text, status, wait_reason, \
          respond_after, received_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )
    .bind(msg.channel.as_str())
    .bind(msg.chat_id)
    .bind(msg.chat_type)
    .bind(msg.tg_user_id)
    .bind(msg.tg_username)
    .bind(msg.display_name)
    .bind(msg.external_msg_id)
    .bind(msg.reply_to_external_id)
    .bind(msg.text)
    .bind(msg.status.as_str())
    .bind(msg.wait_reason.as_str())
    .bind(msg.respond_after)
    .bind(msg.received_at)
    .bind(&now)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;

    sqlx::query(
        "UPDATE tg_message_queue \
         SET respond_after = MAX(respond_after, ?3), updated_at = ?4 \
         WHERE channel = ?1 AND chat_id = ?2 AND status = 'pending'",
    )
    .bind(msg.channel.as_str())
    .bind(msg.chat_id)
    .bind(msg.respond_after)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(inserted)
}

/// Атомарно забрать всю накопленную пачку одного чата, готовую к ответу.
///
/// Чат с зависшими `'processing'`/`'sending'` строками пропускается, чтобы два
/// диспетчера не начали генерировать ответ одновременно. Строгий порядок
/// `external_msg_id ASC` сохраняет хронологию реплик.
pub async fn claim_due_chat_batch(
    pool: &SqlitePool,
    channel: QueueChannel,
    now_ts: i64,
) -> CoreResult<Vec<QueuedMessage>> {
    let mut tx = pool.begin().await?;
    let chat_id: Option<i64> = sqlx::query_scalar(
        "SELECT q.chat_id FROM tg_message_queue q \
         WHERE q.channel = ?1 AND q.status = 'pending' AND q.respond_after <= ?2 \
           AND NOT EXISTS ( \
             SELECT 1 FROM tg_message_queue busy \
             WHERE busy.channel = q.channel AND busy.chat_id = q.chat_id \
               AND busy.status IN ('processing', 'sending') \
           ) \
         GROUP BY q.chat_id \
         ORDER BY MIN(q.respond_after) ASC, q.chat_id ASC LIMIT 1",
    )
    .bind(channel.as_str())
    .bind(now_ts)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(chat_id) = chat_id else {
        return Ok(Vec::new());
    };

    let now = now_iso();
    sqlx::query(
        "UPDATE tg_message_queue SET status = 'processing', updated_at = ?3 \
         WHERE channel = ?1 AND chat_id = ?2 AND status = 'pending'",
    )
    .bind(channel.as_str())
    .bind(chat_id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    let rows = sqlx::query(
        "SELECT id, channel, chat_id, chat_type, tg_user_id, tg_username, \
         display_name, external_msg_id, reply_to_external_id, text, status, wait_reason, \
         respond_after, retry_count, planned_reply_json, sent_external_msg_id, skip_reason, \
         received_at, updated_at, sent_at \
         FROM tg_message_queue \
         WHERE channel = ?1 AND chat_id = ?2 AND status = 'processing' \
         ORDER BY external_msg_id ASC",
    )
    .bind(channel.as_str())
    .bind(chat_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    rows.iter().map(map_row).collect()
}

/// Сохранить сгенерированные пузыри и перевести пачку в `'sending'`.
pub async fn save_planned_reply(
    pool: &SqlitePool,
    ids: &[i64],
    planned_json: &str,
) -> CoreResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut query =
        QueryBuilder::new("UPDATE tg_message_queue SET status = 'sending', planned_reply_json = ");
    query.push_bind(planned_json);
    query.push(", updated_at = ");
    query.push_bind(now_iso());
    query.push(" WHERE id IN (");
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(*id);
    }
    separated.push_unseparated(")");
    query.build().execute(pool).await?;
    Ok(())
}

/// Зафиксировать реально отправленный `sent_external_msg_id`.
pub async fn mark_batch_sent(
    pool: &SqlitePool,
    ids: &[i64],
    sent_external_msg_id: i64,
    sent_at: &str,
) -> CoreResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut query =
        QueryBuilder::new("UPDATE tg_message_queue SET status = 'sent', sent_external_msg_id = ");
    query.push_bind(sent_external_msg_id);
    query.push(", sent_at = ");
    query.push_bind(sent_at);
    query.push(", updated_at = ");
    query.push_bind(now_iso());
    query.push(" WHERE id IN (");
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(*id);
    }
    separated.push_unseparated(")");
    query.build().execute(pool).await?;
    Ok(())
}

/// Отметить пачку как не требующую ответа (`[[NO_REPLY]]`, пауза владелицы и т.д.).
pub async fn mark_batch_skipped(pool: &SqlitePool, ids: &[i64], reason: &str) -> CoreResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut query =
        QueryBuilder::new("UPDATE tg_message_queue SET status = 'skipped', skip_reason = ");
    query.push_bind(reason);
    query.push(", updated_at = ");
    query.push_bind(now_iso());
    query.push(" WHERE id IN (");
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(*id);
    }
    separated.push_unseparated(")");
    query.build().execute(pool).await?;
    Ok(())
}

/// Вернуть пачку в `'pending'` после сетевой ошибки и увеличить `retry_count`.
pub async fn requeue_batch_on_error(
    pool: &SqlitePool,
    ids: &[i64],
    next_respond_after: i64,
) -> CoreResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::new(
        "UPDATE tg_message_queue SET status = 'pending', wait_reason = 'network_retry', \
         respond_after = ",
    );
    query.push_bind(next_respond_after);
    query.push(", retry_count = retry_count + 1, updated_at = ");
    query.push_bind(now_iso());
    query.push(" WHERE id IN (");
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(*id);
    }
    separated.push_unseparated(")");
    query.build().execute(pool).await?;
    Ok(())
}

/// Восстановить зависшие после аварийного рестарта задачи.
pub async fn recover_interrupted_jobs(
    pool: &SqlitePool,
    channel: QueueChannel,
    now_ts: i64,
) -> CoreResult<u64> {
    let result = sqlx::query(
        "UPDATE tg_message_queue \
         SET status = 'pending', wait_reason = 'network_retry', \
             respond_after = ?2, retry_count = retry_count + 1, updated_at = ?3 \
         WHERE channel = ?1 AND status IN ('processing', 'sending')",
    )
    .bind(channel.as_str())
    .bind(now_ts)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Все ещё ожидающие записи чата — используются при перехвате ответа владельцы.
pub async fn pending_ids_for_chat(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
) -> CoreResult<Vec<i64>> {
    let ids = sqlx::query_scalar(
        "SELECT id FROM tg_message_queue \
         WHERE channel = ?1 AND chat_id = ?2 AND status = 'pending' ORDER BY id",
    )
    .bind(channel.as_str())
    .bind(chat_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}
/// Максимальный известный `msg_id` для чата: и очередь, и кэш бота из `telegram_chats`.
pub async fn max_known_external_msg_id(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
) -> CoreResult<Option<i64>> {
    let max_id: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(msg_id) FROM ( \
           SELECT MAX(external_msg_id) AS msg_id FROM tg_message_queue \
           WHERE channel = ?1 AND chat_id = ?2 \
           UNION ALL \
           SELECT last_bot_msg_id AS msg_id FROM telegram_chats WHERE chat_id = ?2 \
         )",
    )
    .bind(channel.as_str())
    .bind(chat_id)
    .fetch_one(pool)
    .await?;
    Ok(max_id)
}

/// Последние 50 записей для административного просмотра.
pub async fn list_recent(pool: &SqlitePool) -> CoreResult<Vec<QueuedMessage>> {
    let rows = sqlx::query(
        "SELECT id, channel, chat_id, chat_type, tg_user_id, tg_username, \
         display_name, external_msg_id, reply_to_external_id, text, status, wait_reason, \
         respond_after, retry_count, planned_reply_json, sent_external_msg_id, skip_reason, \
         received_at, updated_at, sent_at \
         FROM tg_message_queue ORDER BY id DESC LIMIT 50",
    )
    .fetch_all(pool)
    .await?;
    rows.iter().map(map_row).collect()
}

/// Кнопка «Ответить прямо сейчас»: сделать все `'pending'` строки чата готовыми к отправке.
pub async fn flush_chat(pool: &SqlitePool, chat_id: i64, now_ts: i64) -> CoreResult<u64> {
    let result = sqlx::query(
        "UPDATE tg_message_queue \
         SET respond_after = ?2, wait_reason = 'active_dialog', updated_at = ?3 \
         WHERE chat_id = ?1 AND status = 'pending'",
    )
    .bind(chat_id)
    .bind(now_ts)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::now_iso;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    async fn test_pool() -> SqlitePool {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:").expect("memory sqlite");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("connect");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrate");
        pool
    }

    fn incoming<'a>(
        chat_id: i64,
        msg_id: i64,
        text: &'a str,
        respond_after: i64,
    ) -> IncomingMessage<'a> {
        IncomingMessage {
            channel: QueueChannel::Mtproto,
            chat_id,
            chat_type: "private",
            tg_user_id: "42",
            tg_username: Some("neighbour"),
            display_name: Some("Сосед"),
            external_msg_id: msg_id,
            reply_to_external_id: None,
            text,
            status: QueueStatus::Pending,
            wait_reason: WaitReason::ActiveDialog,
            respond_after,
            received_at: "2026-12-08T00:00:00.000Z",
        }
    }

    async fn count(pool: &SqlitePool, status: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM tg_message_queue WHERE status = ?1")
            .bind(status)
            .fetch_one(pool)
            .await
            .expect("count")
    }

    #[tokio::test]
    async fn enqueue_is_idempotent_and_shifts_whole_pending_batch() {
        let pool = test_pool().await;
        assert!(
            enqueue_incoming(&pool, incoming(1, 10, "первое", 100))
                .await
                .expect("enqueue")
        );
        assert!(
            enqueue_incoming(&pool, incoming(1, 11, "второе", 105))
                .await
                .expect("enqueue")
        );
        let shifted = 300;
        assert!(
            !enqueue_incoming(&pool, incoming(1, 10, "первое", shifted))
                .await
                .expect("dedupe")
        );

        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT external_msg_id, respond_after FROM tg_message_queue \
             WHERE chat_id = 1 ORDER BY external_msg_id",
        )
        .fetch_all(&pool)
        .await
        .expect("rows");
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|(_, respond_after)| *respond_after == shifted)
        );
    }

    #[tokio::test]
    async fn claim_orders_batch_and_skips_stuck_chat() {
        let pool = test_pool().await;
        enqueue_incoming(&pool, incoming(1, 20, "второе", 100))
            .await
            .expect("enqueue");
        enqueue_incoming(&pool, incoming(1, 19, "первое", 100))
            .await
            .expect("enqueue");
        enqueue_incoming(&pool, incoming(2, 30, "зависшее", 100))
            .await
            .expect("enqueue");
        sqlx::query("UPDATE tg_message_queue SET status = 'sending' WHERE chat_id = 2")
            .execute(&pool)
            .await
            .expect("stuck");

        let batch = claim_due_chat_batch(&pool, QueueChannel::Mtproto, 100)
            .await
            .expect("claim");
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].chat_id, 1);
        assert_eq!(batch[0].external_msg_id, 19);
        assert_eq!(batch[1].external_msg_id, 20);
        assert!(
            batch
                .iter()
                .all(|row| row.status == QueueStatus::Processing)
        );
    }

    #[tokio::test]
    async fn full_transition_to_sent() {
        let pool = test_pool().await;
        enqueue_incoming(&pool, incoming(1, 10, "привет", 100))
            .await
            .expect("enqueue");
        let batch = claim_due_chat_batch(&pool, QueueChannel::Mtproto, 100)
            .await
            .expect("claim");
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();

        save_planned_reply(&pool, &ids, "[{\"text\":\"привет\"}]")
            .await
            .expect("plan");
        assert_eq!(count(&pool, "sending").await, 1);

        mark_batch_sent(&pool, &ids, 777, "2026-12-08T10:00:00.000Z")
            .await
            .expect("sent");
        let row = &list_recent(&pool).await.expect("list")[0];
        assert_eq!(row.status, QueueStatus::Sent);
        assert_eq!(row.sent_external_msg_id, Some(777));
        assert_eq!(row.sent_at.as_deref(), Some("2026-12-08T10:00:00.000Z"));
    }

    #[tokio::test]
    async fn skipped_and_network_retry_transitions() {
        let pool = test_pool().await;
        enqueue_incoming(&pool, incoming(1, 10, "молчание", 100))
            .await
            .expect("enqueue");
        let batch = claim_due_chat_batch(&pool, QueueChannel::Mtproto, 100)
            .await
            .expect("claim");
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        mark_batch_skipped(&pool, &ids, "no_reply")
            .await
            .expect("skip");
        let row = &list_recent(&pool).await.expect("list")[0];
        assert_eq!(row.status, QueueStatus::Skipped);
        assert_eq!(row.skip_reason.as_deref(), Some("no_reply"));

        sqlx::query(
            "UPDATE tg_message_queue SET status = 'pending', respond_after = 100 WHERE id = ?1",
        )
        .bind(ids[0])
        .execute(&pool)
        .await
        .expect("reset");
        let batch = claim_due_chat_batch(&pool, QueueChannel::Mtproto, 100)
            .await
            .expect("reclaim");
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        requeue_batch_on_error(&pool, &ids, 500)
            .await
            .expect("requeue");
        let row = &list_recent(&pool).await.expect("list")[0];
        assert_eq!(row.status, QueueStatus::Pending);
        assert_eq!(row.wait_reason, WaitReason::NetworkRetry);
        assert_eq!(row.retry_count, 1);
        assert_eq!(row.respond_after, 500);
    }

    #[tokio::test]
    async fn recovery_returns_interrupted_jobs_to_pending() {
        let pool = test_pool().await;
        enqueue_incoming(&pool, incoming(1, 10, "обрыв", 100))
            .await
            .expect("enqueue");
        let batch = claim_due_chat_batch(&pool, QueueChannel::Mtproto, 100)
            .await
            .expect("claim");
        save_planned_reply(
            &pool,
            &batch.iter().map(|row| row.id).collect::<Vec<_>>(),
            "[]",
        )
        .await
        .expect("plan");

        let recovered = recover_interrupted_jobs(&pool, QueueChannel::Mtproto, 900)
            .await
            .expect("recover");
        assert_eq!(recovered, 1);
        let row = &list_recent(&pool).await.expect("list")[0];
        assert_eq!(row.status, QueueStatus::Pending);
        assert_eq!(row.wait_reason, WaitReason::NetworkRetry);
        assert_eq!(row.respond_after, 900);
        assert_eq!(row.retry_count, 1);
    }

    #[tokio::test]
    async fn max_known_id_uses_queue_and_cached_bot_message() {
        let pool = test_pool().await;
        enqueue_incoming(&pool, incoming(7, 40, "входящее", 100))
            .await
            .expect("enqueue");
        let person_id = uuid::Uuid::now_v7().to_string();
        sqlx::query("INSERT INTO persons (id, canonical_name, detected_gender, gender_confidence, created_at, updated_at) VALUES (?1, NULL, 'unknown', 0.0, ?2, ?2)")
            .bind(&person_id)
            .bind(now_iso())
            .execute(&pool)
            .await
            .expect("person");
        sqlx::query("INSERT INTO telegram_chats (chat_id, person_id, channel_type, username, last_bot_msg_id, pending_after_pause, updated_at) VALUES (7, ?1, 'private', NULL, 55, 0, ?2)")
            .bind(&person_id)
            .bind(now_iso())
            .execute(&pool)
            .await
            .expect("chat");

        assert_eq!(
            max_known_external_msg_id(&pool, QueueChannel::Mtproto, 7)
                .await
                .expect("max"),
            Some(55)
        );
    }
}
