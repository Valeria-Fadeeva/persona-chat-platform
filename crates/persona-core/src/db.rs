// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Слой персистенса на базе SQLite WAL (`sqlx`):
//! инициализация пула с обязательными PRAGMA, миграции, управление личностями (`persons`),
//! канальными аккаунтами (`users`), сообщениями (`messages`), типизированной памятью
//! (`memory_items` с `Supersession` и `Temporal Recall`) и журналом безопасности.

use std::{path::Path, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{
    Row,
    sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
    },
};
use uuid::Uuid;

use crate::{
    error::CoreResult,
    gender_detector::Gender,
    weibull::{MemoryType, Veracity, compute_memory_rank},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Web,
    Telegram,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Telegram => "telegram",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PersonRecord {
    pub id: String,
    pub canonical_name: Option<String>,
    pub detected_gender: Gender,
    pub gender_confidence: f32,
}

#[derive(Debug, Clone)]
pub struct UserRecord {
    pub id: String,
    pub person_id: String,
    pub channel: String,
    pub external_id: String,
    pub tg_username: Option<String>,
    pub display_name: Option<String>,
    pub trust_score: i32,
    pub is_banned: bool,
    pub ban_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageRecord {
    pub id: i64,
    pub person_id: String,
    pub user_id: String,
    pub channel: String,
    pub external_msg_id: Option<i64>,
    pub reply_to_message_id: Option<i64>,
    pub role: String,
    pub content: String,
    pub reasoning_trace: Option<String>,
    pub reasoning_mode: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewMessage<'a> {
    pub person_id: &'a str,
    pub user_id: &'a str,
    pub session_id: Option<&'a str>,
    pub channel: ChannelKind,
    pub external_msg_id: Option<i64>,
    pub reply_to_message_id: Option<i64>,
    pub role: &'a str,
    pub content: &'a str,
    pub raw_llm_output: Option<&'a str>,
    pub reasoning_trace: Option<&'a str>,
    pub reasoning_mode: Option<&'a str>,
    pub latency_ms: Option<i64>,
    pub tokens_out: Option<i64>,
    pub owner_override: bool,
}

#[derive(Debug, Clone)]
pub struct RankedMemory {
    pub id: i64,
    pub memory_type: MemoryType,
    pub subject_key: Option<String>,
    pub content: String,
    pub status: String,
    pub rank_score: f64,
    pub created_at: String,
}

/// Открыть пул SQLite WAL с обязательными PRAGMA и применить миграции.
pub async fn init_sqlite_pool(db_path: &Path) -> CoreResult<SqlitePool> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let url = format!("sqlite://{}", db_path.display());
    let opts = SqliteConnectOptions::from_str(&url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(std::time::Duration::from_millis(5000))
        .pragma("cache_size", "-65536")
        .pragma("temp_store", "MEMORY");

    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;

    sqlx::migrate!("../../migrations").run(&pool).await?;
    Ok(pool)
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Получить или создать канальный аккаунт `users` и связанную каноническую личность `persons`.
pub async fn get_or_create_user(
    pool: &SqlitePool,
    channel: ChannelKind,
    external_id: &str,
    tg_username: Option<&str>,
    display_name: Option<&str>,
) -> CoreResult<(UserRecord, PersonRecord, bool)> {
    let now = now_iso();
    if let Some(row) = sqlx::query(
        "SELECT id, person_id, channel, external_id, tg_username, display_name, trust_score, is_banned, ban_reason \
         FROM users WHERE channel = ?1 AND external_id = ?2",
    )
    .bind(channel.as_str())
    .bind(external_id)
    .fetch_optional(pool)
    .await?
    {
        let user = UserRecord {
            id: row.try_get("id")?,
            person_id: row.try_get("person_id")?,
            channel: row.try_get("channel")?,
            external_id: row.try_get("external_id")?,
            tg_username: row.try_get("tg_username")?,
            display_name: row.try_get("display_name")?,
            trust_score: row.try_get("trust_score")?,
            is_banned: row.try_get::<i64, _>("is_banned")? != 0,
            ban_reason: row.try_get("ban_reason")?,
        };
        sqlx::query("UPDATE users SET last_seen_at = ?1, tg_username = COALESCE(?2, tg_username), display_name = COALESCE(?3, display_name) WHERE id = ?4")
            .bind(&now)
            .bind(tg_username)
            .bind(display_name)
            .bind(&user.id)
            .execute(pool)
            .await?;
        let person = get_person(pool, &user.person_id).await?;
        return Ok((user, person, false));
    }

    let person_id = Uuid::now_v7().to_string();
    let user_id = Uuid::now_v7().to_string();
    let mut tx = pool.begin().await?;

    sqlx::query(
        "INSERT INTO persons (id, canonical_name, detected_gender, gender_confidence, created_at, updated_at) \
         VALUES (?1, ?2, 'unknown', 0.0, ?3, ?3)",
    )
    .bind(&person_id)
    .bind(display_name)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO users (id, person_id, channel, external_id, tg_username, display_name, created_at, last_seen_at, trust_score, is_banned) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, 100, 0)",
    )
    .bind(&user_id)
    .bind(&person_id)
    .bind(channel.as_str())
    .bind(external_id)
    .bind(tg_username)
    .bind(display_name)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    let user = UserRecord {
        id: user_id,
        person_id: person_id.clone(),
        channel: channel.as_str().to_string(),
        external_id: external_id.to_string(),
        tg_username: tg_username.map(str::to_owned),
        display_name: display_name.map(str::to_owned),
        trust_score: 100,
        is_banned: false,
        ban_reason: None,
    };
    let person = PersonRecord {
        id: person_id,
        canonical_name: display_name.map(str::to_owned),
        detected_gender: Gender::Unknown,
        gender_confidence: 0.0,
    };
    Ok((user, person, true))
}

/// `trust_score` и `is_banned` пользователя Telegram по внешнему ID.
///
/// Отсутствие записи означает ещё не созданного пользователя: доверие по умолчанию 100,
/// блокировки нет. Значение читается диспетчером очереди до вызова оркестратора.
pub async fn telegram_user_trust(pool: &SqlitePool, external_id: &str) -> CoreResult<(i32, bool)> {
    let row = sqlx::query(
        "SELECT trust_score, is_banned FROM users \
         WHERE channel = ?1 AND external_id = ?2",
    )
    .bind(ChannelKind::Telegram.as_str())
    .bind(external_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok((100, false));
    };
    Ok((
        row.try_get("trust_score")?,
        row.try_get::<i64, _>("is_banned")? != 0,
    ))
}

pub async fn get_person(pool: &SqlitePool, person_id: &str) -> CoreResult<PersonRecord> {
    let row = sqlx::query(
        "SELECT id, canonical_name, detected_gender, gender_confidence FROM persons WHERE id = ?1",
    )
    .bind(person_id)
    .fetch_one(pool)
    .await?;

    let gender_str: String = row.try_get("detected_gender")?;
    let conf: f64 = row.try_get("gender_confidence")?;
    Ok(PersonRecord {
        id: row.try_get("id")?,
        canonical_name: row.try_get("canonical_name")?,
        detected_gender: Gender::from_db(&gender_str),
        gender_confidence: conf as f32,
    })
}

pub async fn update_person_gender(
    pool: &SqlitePool,
    person_id: &str,
    gender: Gender,
    confidence: f32,
) -> CoreResult<()> {
    sqlx::query(
        "UPDATE persons SET detected_gender = ?1, gender_confidence = ?2, updated_at = ?3 WHERE id = ?4",
    )
    .bind(gender.as_str())
    .bind(f64::from(confidence))
    .bind(now_iso())
    .bind(person_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn insert_message(pool: &SqlitePool, msg: &NewMessage<'_>) -> CoreResult<i64> {
    let res = sqlx::query(
        "INSERT INTO messages (person_id, user_id, session_id, channel, external_msg_id, \
         reply_to_message_id, role, content, raw_llm_output, reasoning_trace, reasoning_mode, \
         latency_ms, tokens_out, owner_override, created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
    )
    .bind(msg.person_id)
    .bind(msg.user_id)
    .bind(msg.session_id)
    .bind(msg.channel.as_str())
    .bind(msg.external_msg_id)
    .bind(msg.reply_to_message_id)
    .bind(msg.role)
    .bind(msg.content)
    .bind(msg.raw_llm_output)
    .bind(msg.reasoning_trace)
    .bind(msg.reasoning_mode)
    .bind(msg.latency_ms)
    .bind(msg.tokens_out)
    .bind(msg.owner_override)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn fetch_recent_messages(
    pool: &SqlitePool,
    person_id: &str,
    limit: i64,
) -> CoreResult<Vec<MessageRecord>> {
    let rows = sqlx::query(
        "SELECT id, person_id, user_id, channel, external_msg_id, reply_to_message_id, \
         role, content, reasoning_trace, reasoning_mode, created_at \
         FROM messages WHERE person_id = ?1 ORDER BY id DESC LIMIT ?2",
    )
    .bind(person_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(MessageRecord {
            id: r.try_get("id")?,
            person_id: r.try_get("person_id")?,
            user_id: r.try_get("user_id")?,
            channel: r.try_get("channel")?,
            external_msg_id: r.try_get("external_msg_id")?,
            reply_to_message_id: r.try_get("reply_to_message_id")?,
            role: r.try_get("role")?,
            content: r.try_get("content")?,
            reasoning_trace: r.try_get("reasoning_trace")?,
            reasoning_mode: r.try_get("reasoning_mode")?,
            created_at: r.try_get("created_at")?,
        });
    }
    out.reverse();
    Ok(out)
}

pub async fn fetch_message_by_id(
    pool: &SqlitePool,
    person_id: &str,
    message_id: i64,
) -> CoreResult<Option<MessageRecord>> {
    let r = sqlx::query(
        "SELECT id, person_id, user_id, channel, external_msg_id, reply_to_message_id, \
         role, content, reasoning_trace, reasoning_mode, created_at \
         FROM messages WHERE person_id = ?1 AND id = ?2",
    )
    .bind(person_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;

    let Some(r) = r else { return Ok(None) };
    Ok(Some(MessageRecord {
        id: r.try_get("id")?,
        person_id: r.try_get("person_id")?,
        user_id: r.try_get("user_id")?,
        channel: r.try_get("channel")?,
        external_msg_id: r.try_get("external_msg_id")?,
        reply_to_message_id: r.try_get("reply_to_message_id")?,
        role: r.try_get("role")?,
        content: r.try_get("content")?,
        reasoning_trace: r.try_get("reasoning_trace")?,
        reasoning_mode: r.try_get("reasoning_mode")?,
        created_at: r.try_get("created_at")?,
    }))
}

/// Записать новый элемент памяти с битемпоральным закрытием (`Supersession`) по `subject_key`.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_memory_item(
    pool: &SqlitePool,
    person_id: &str,
    user_id: &str,
    channel: ChannelKind,
    mem_type: MemoryType,
    subject_key: Option<&str>,
    content: &str,
    veracity: Veracity,
    confidence: f64,
) -> CoreResult<i64> {
    let now = now_iso();
    let status = if mem_type == MemoryType::Commitment {
        "open"
    } else {
        "active"
    };
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "INSERT INTO memory_items (person_id, user_id, channel, memory_type, subject_key, \
         content, veracity, confidence, status, valid_from, created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)",
    )
    .bind(person_id)
    .bind(user_id)
    .bind(channel.as_str())
    .bind(mem_type.as_str())
    .bind(subject_key)
    .bind(content)
    .bind(veracity.as_str())
    .bind(confidence)
    .bind(status)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    let new_id = res.last_insert_rowid();

    if let Some(key) = subject_key {
        sqlx::query(
            "UPDATE memory_items SET valid_until = ?1, superseded_by = ?2 \
             WHERE person_id = ?3 AND subject_key = ?4 AND id != ?2 \
             AND valid_until IS NULL AND superseded_by IS NULL",
        )
        .bind(&now)
        .bind(new_id)
        .bind(person_id)
        .bind(key)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(new_id)
}

/// Выборка активных элементов памяти личности с ранжированием по кривой Вейбулла и Veracity.
pub async fn recall_typed_memories(
    pool: &SqlitePool,
    person_id: &str,
    top_k: usize,
) -> CoreResult<Vec<RankedMemory>> {
    let rows = sqlx::query(
        "SELECT id, memory_type, subject_key, content, veracity, confidence, status, created_at \
         FROM memory_items WHERE person_id = ?1 AND valid_until IS NULL AND superseded_by IS NULL",
    )
    .bind(person_id)
    .fetch_all(pool)
    .await?;

    let now = Utc::now();
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let mtype = MemoryType::from_db(&r.try_get::<String, _>("memory_type")?);
        let ver = Veracity::from_db(&r.try_get::<String, _>("veracity")?);
        let conf: f64 = r.try_get("confidence")?;
        let status: String = r.try_get("status")?;
        let created_at: String = r.try_get("created_at")?;
        let age_hours = DateTime::parse_from_rfc3339(&created_at)
            .map(|dt| (now - dt.with_timezone(&Utc)).num_minutes() as f64 / 60.0)
            .unwrap_or(0.0);
        let is_open = mtype == MemoryType::Commitment && status == "open";
        let rank_score = compute_memory_rank(mtype, ver, conf, age_hours, is_open);

        items.push(RankedMemory {
            id: r.try_get("id")?,
            memory_type: mtype,
            subject_key: r.try_get("subject_key")?,
            content: r.try_get("content")?,
            status,
            rank_score,
            created_at,
        });
    }
    items.sort_by(|a, b| b.rank_score.total_cmp(&a.rank_score));
    items.truncate(top_k);
    Ok(items)
}

/// Временной канал поиска (`Temporal Recall Lane`) строго по `person_id`.
pub async fn recall_temporal_messages(
    pool: &SqlitePool,
    person_id: &str,
    start_iso: &str,
    end_iso: &str,
    limit: i64,
) -> CoreResult<Vec<MessageRecord>> {
    let rows = sqlx::query(
        "SELECT id, person_id, user_id, channel, external_msg_id, reply_to_message_id, \
         role, content, reasoning_trace, reasoning_mode, created_at \
         FROM messages WHERE person_id = ?1 AND created_at >= ?2 AND created_at <= ?3 \
         ORDER BY created_at ASC LIMIT ?4",
    )
    .bind(person_id)
    .bind(start_iso)
    .bind(end_iso)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(MessageRecord {
            id: r.try_get("id")?,
            person_id: r.try_get("person_id")?,
            user_id: r.try_get("user_id")?,
            channel: r.try_get("channel")?,
            external_msg_id: r.try_get("external_msg_id")?,
            reply_to_message_id: r.try_get("reply_to_message_id")?,
            role: r.try_get("role")?,
            content: r.try_get("content")?,
            reasoning_trace: r.try_get("reasoning_trace")?,
            reasoning_mode: r.try_get("reasoning_mode")?,
            created_at: r.try_get("created_at")?,
        });
    }
    Ok(out)
}
