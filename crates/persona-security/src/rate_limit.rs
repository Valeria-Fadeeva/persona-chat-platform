// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Уровни 5, 6 и 9 — Многоуровневый Rate Limiter (`governor`), динамический `trust_score`,
//! tarpit при падении доверия и журнал событий `security_events`.

use std::{num::NonZeroU32, sync::Arc};

use chrono::Utc;
use governor::{Quota, RateLimiter, clock::DefaultClock, state::keyed::DashMapStateStore};
use serde_json::Value;
use sqlx::{Row, sqlite::SqlitePool};
use tokio::sync::Semaphore;

use crate::error::{SecResult, SecurityError};

type KeyedLimiter = RateLimiter<String, DashMapStateStore<String>, DefaultClock>;

#[derive(Clone)]
pub struct SecurityGate {
    ip_limiter: Arc<KeyedLimiter>,
    session_limiter: Arc<KeyedLimiter>,
    pub llm_slots: Arc<Semaphore>,
    pub hmac_secret: Vec<u8>,
}

impl SecurityGate {
    pub fn new(
        per_ip_per_min: u32,
        per_session_per_min: u32,
        max_llm_slots: usize,
        hmac_secret: Vec<u8>,
    ) -> Self {
        let ip_quota =
            Quota::per_minute(NonZeroU32::new(per_ip_per_min.max(1)).unwrap_or(NonZeroU32::MIN));
        let sess_quota = Quota::per_minute(
            NonZeroU32::new(per_session_per_min.max(1)).unwrap_or(NonZeroU32::MIN),
        );

        Self {
            ip_limiter: Arc::new(RateLimiter::keyed(ip_quota)),
            session_limiter: Arc::new(RateLimiter::keyed(sess_quota)),
            llm_slots: Arc::new(Semaphore::new(max_llm_slots.max(1))),
            hmac_secret,
        }
    }

    pub fn check_ip_rate(&self, ip_key: &str) -> SecResult<()> {
        self.ip_limiter
            .check_key(&ip_key.to_string())
            .map_err(|_| SecurityError::RateLimited)
    }

    pub fn check_session_rate(&self, session_id: &str) -> SecResult<()> {
        self.session_limiter
            .check_key(&session_id.to_string())
            .map_err(|_| SecurityError::RateLimited)
    }
}

/// Зафиксировать инцидент безопасности в `security_events` и обновить `trust_score` пользователя.
#[allow(clippy::too_many_arguments)]
pub async fn record_security_event(
    pool: &SqlitePool,
    ip_hash: &str,
    user_id: Option<&str>,
    level_triggered: u8,
    event_type: &str,
    score_delta: i32,
    ban_threshold: i32,
    details: Option<Value>,
) -> SecResult<i32> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let details_str = details.map(|v| v.to_string());

    sqlx::query(
        "INSERT INTO security_events (ip_hash, user_id, level_triggered, event_type, score_delta, details_json, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(ip_hash)
    .bind(user_id)
    .bind(i64::from(level_triggered.clamp(1, 9)))
    .bind(event_type)
    .bind(score_delta)
    .bind(details_str)
    .bind(&now)
    .execute(pool)
    .await?;

    let Some(uid) = user_id else {
        return Ok(100);
    };

    let current: i32 = sqlx::query("SELECT trust_score FROM users WHERE id = ?1")
        .bind(uid)
        .fetch_optional(pool)
        .await?
        .and_then(|r| r.try_get::<i32, _>("trust_score").ok())
        .unwrap_or(100);

    let updated = (current + score_delta).clamp(0, 100);
    let should_ban = updated < ban_threshold;

    sqlx::query(
        "UPDATE users SET trust_score = ?1, is_banned = CASE WHEN ?2 THEN 1 ELSE is_banned END, \
         ban_reason = CASE WHEN ?2 THEN ?3 ELSE ban_reason END WHERE id = ?4",
    )
    .bind(updated)
    .bind(should_ban)
    .bind(format!("автоматическая блокировка: {event_type}"))
    .bind(uid)
    .execute(pool)
    .await?;

    Ok(updated)
}
