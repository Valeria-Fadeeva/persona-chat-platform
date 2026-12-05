// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Сквозная идентификация (`Web <-> Telegram`) и слияние профилей (`IdentityLinker`):
//! 1. Детерминированный одноразовый код `TG-XXXX-XXXX` (TTL 24ч, confidence = 1.0).
//! 2. Точное совпадение контактов (`@username`, телефон, email, confidence = 0.98).
//! 3. Вероятностный Pattern Matching по стилю, полу и фактам (порог авто-слияния >= 0.92).

use chrono::{Duration, Utc};
use rand::RngExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sqlx::{Row, sqlite::SqlitePool};

use crate::{
    config::IdentityLinkerConfig,
    db::{ChannelKind, now_iso, upsert_memory_item},
    error::{CoreError, CoreResult},
    weibull::{MemoryType, Veracity},
};

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const DEV_CODE_PREFIX: &str = "DEV-";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkCodeResponse {
    pub link_code: String,
    pub deep_link_url: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LinkOutcome {
    AlreadyLinked {
        canonical_person_id: String,
    },
    Confirmed {
        canonical_person_id: String,
        method: &'static str,
        confidence: f32,
    },
    SoftCandidate {
        candidate_person_id: String,
        score: f32,
    },
    NotMatched,
}

/// Сгенерировать криптографический одноразовый код `TG-XXXX-XXXX`.
pub fn generate_invite_code_str() -> String {
    let mut rng = rand::rng();
    let mut part1 = String::with_capacity(4);
    let mut part2 = String::with_capacity(4);
    for _ in 0..4 {
        let idx = rng.random_range(0..CODE_ALPHABET.len());
        part1.push(CODE_ALPHABET[idx] as char);
    }
    for _ in 0..4 {
        let idx = rng.random_range(0..CODE_ALPHABET.len());
        part2.push(CODE_ALPHABET[idx] as char);
    }
    format!("TG-{part1}-{part2}")
}

/// Извлечь код вида `TG-XXXX-XXXX` из произвольного сообщения.
pub fn extract_invite_code(text: &str) -> Option<String> {
    let re = Regex::new(r"(?i)\bTG-[A-Z0-9]{4}-[A-Z0-9]{4}\b").ok()?;
    re.find(text).map(|m| m.as_str().to_ascii_uppercase())
}

/// Сгенерировать криптографический код `DEV-XXXX-XXXX` для связки браузерных устройств.
fn generate_device_code_str() -> String {
    let mut rng = rand::rng();
    let mut code = String::with_capacity(13);
    code.push_str(DEV_CODE_PREFIX);
    for part in 0..2 {
        if part == 1 {
            code.push('-');
        }
        for _ in 0..4 {
            let idx = rng.random_range(0..CODE_ALPHABET.len());
            code.push(CODE_ALPHABET[idx] as char);
        }
    }
    code
}

/// Канонизировать и строго проверить код `DEV-XXXX-XXXX` (алфавит без I/O/0/1).
fn parse_device_code(raw_code: &str) -> CoreResult<String> {
    let code = raw_code.trim().to_ascii_uppercase();
    let bytes = code.as_bytes();
    let valid = bytes.len() == 13
        && code.starts_with(DEV_CODE_PREFIX)
        && bytes[8] == b'-'
        && (4..8)
            .chain(9..13)
            .all(|i| CODE_ALPHABET.contains(&bytes[i]));
    if valid {
        Ok(code)
    } else {
        Err(CoreError::IdentityLink(
            "ожидается код формата DEV-XXXX-XXXX".into(),
        ))
    }
}

/// Извлечь упомянутый `@username` Telegram из реплики пользователя и сохранить как `contact:telegram`.
pub async fn extract_and_store_tg_handle(
    pool: &SqlitePool,
    person_id: &str,
    user_id: &str,
    channel: ChannelKind,
    text: &str,
) -> CoreResult<Option<String>> {
    let Ok(re) = Regex::new(r"(?:^|\s)@([a-zA-Z0-9_]{5,32})\b") else {
        return Ok(None);
    };
    let Some(caps) = re.captures(text) else {
        return Ok(None);
    };
    let handle = caps.get(1).map(|m| m.as_str().to_ascii_lowercase());
    if let Some(ref h) = handle {
        upsert_memory_item(
            pool,
            person_id,
            user_id,
            channel,
            MemoryType::Profile,
            Some("contact:telegram"),
            &format!("@{h}"),
            Veracity::Stated,
            0.98,
        )
        .await?;
    }
    Ok(handle)
}

/// Выпустить одноразовый код привязки для веб-пользователя.
pub async fn create_web_invite_code(
    pool: &SqlitePool,
    person_id: &str,
    web_user_id: &str,
    persona_tg_username: &str,
    cfg: &IdentityLinkerConfig,
) -> CoreResult<LinkCodeResponse> {
    let code = generate_invite_code_str();
    let now = Utc::now();
    let expires = now + Duration::hours(cfg.invite_code_ttl_hours.max(1));
    let now_s = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let exp_s = expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    sqlx::query(
        "INSERT INTO identity_links (person_id, web_user_id, link_code, method, confidence, status, expires_at, created_at) \
         VALUES (?1, ?2, ?3, 'invite_code', 1.0, 'pending', ?4, ?5)",
    )
    .bind(person_id)
    .bind(web_user_id)
    .bind(&code)
    .bind(&exp_s)
    .bind(&now_s)
    .execute(pool)
    .await?;

    let clean_bot = persona_tg_username.trim_start_matches('@');
    let deep_link_url = format!("tg://resolve?domain={clean_bot}&text={code}");
    Ok(LinkCodeResponse {
        link_code: code,
        deep_link_url,
        expires_at: exp_s,
    })
}

/// Попытка привязать Telegram-аккаунт по одноразовому коду `TG-XXXX-XXXX`.
pub async fn redeem_invite_code(
    pool: &SqlitePool,
    tg_user_id: &str,
    tg_current_person_id: &str,
    code: &str,
) -> CoreResult<Option<String>> {
    let now_s = now_iso();
    let row = sqlx::query(
        "SELECT id, person_id, expires_at FROM identity_links \
         WHERE link_code = ?1 AND status = 'pending'",
    )
    .bind(code)
    .fetch_optional(pool)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };
    let link_id: i64 = row.try_get("id")?;
    let target_person_id: String = row.try_get("person_id")?;
    let expires_at: Option<String> = row.try_get("expires_at")?;

    if let Some(exp) = expires_at
        && exp < now_s
    {
        sqlx::query("UPDATE identity_links SET status = 'rejected' WHERE id = ?1")
            .bind(link_id)
            .execute(pool)
            .await?;
        return Err(CoreError::IdentityLink(
            "срок действия кода привязки истёк".into(),
        ));
    }

    if target_person_id != tg_current_person_id {
        merge_person_records(pool, &target_person_id, tg_current_person_id).await?;
    }

    sqlx::query("UPDATE identity_links SET tg_user_id = ?1, status = 'confirmed' WHERE id = ?2")
        .bind(tg_user_id)
        .bind(link_id)
        .execute(pool)
        .await?;

    Ok(Some(target_person_id))
}

/// Вычислить стилометрическое и фактологическое сходство между репликой в Telegram и веб-историей.
pub fn compute_stylometry_similarity(tg_text: &str, web_corpus: &str) -> f32 {
    if tg_text.trim().is_empty() || web_corpus.trim().is_empty() {
        return 0.0;
    }
    let mut score = 0.0f32;
    let tg_low = tg_text.to_lowercase();
    let web_low = web_corpus.to_lowercase();

    // Совпадение характерных смайлов и маркеров пунктуации
    for marker in [";d", "=)", ":)", "))", "😅", "😊", "🤗"] {
        if tg_low.contains(marker) && web_low.contains(marker) {
            score += 0.15;
        }
    }

    // Пересечение значимых слов (длиной >= 4 символов)
    let tg_words: std::collections::HashSet<&str> = tg_low
        .split(|c: char| !c.is_alphabetic() && c != 'ё')
        .filter(|w| w.chars().count() >= 4)
        .collect();
    let web_words: std::collections::HashSet<&str> = web_low
        .split(|c: char| !c.is_alphabetic() && c != 'ё')
        .filter(|w| w.chars().count() >= 4)
        .collect();

    if !tg_words.is_empty() && !web_words.is_empty() {
        let inter = tg_words.intersection(&web_words).count() as f32;
        let union = tg_words.union(&web_words).count() as f32;
        score += (inter / union) * 0.70;
    }

    score.min(1.0)
}

/// Единая точка входа при получении сообщения в Telegram: проверяет код, `@username` и Pattern Matching.
pub async fn resolve_telegram_identity(
    pool: &SqlitePool,
    tg_user_id: &str,
    tg_person_id: &str,
    tg_username: Option<&str>,
    incoming_text: &str,
    cfg: &IdentityLinkerConfig,
) -> CoreResult<LinkOutcome> {
    // 0. Проверяем, не привязан ли уже этот person_id к веб-аккаунту
    let existing_web: Option<String> =
        sqlx::query_scalar("SELECT id FROM users WHERE person_id = ?1 AND channel = 'web' LIMIT 1")
            .bind(tg_person_id)
            .fetch_optional(pool)
            .await?;
    if existing_web.is_some() {
        return Ok(LinkOutcome::AlreadyLinked {
            canonical_person_id: tg_person_id.to_string(),
        });
    }

    // 1. Уровень 1 — одноразовый инвайт-код TG-XXXX-XXXX
    if let Some(code) = extract_invite_code(incoming_text)
        && let Some(canonical_id) =
            redeem_invite_code(pool, tg_user_id, tg_person_id, &code).await?
    {
        return Ok(LinkOutcome::Confirmed {
            canonical_person_id: canonical_id,
            method: "invite_code",
            confidence: 1.0,
        });
    }

    // 2. Уровень 2 — точное совпадение оставленного в веб-чате @username
    if let Some(uname) = tg_username {
        let normalized = format!("@{}", uname.trim_start_matches('@').to_ascii_lowercase());
        let matched_person: Option<String> = sqlx::query_scalar(
            "SELECT person_id FROM memory_items \
             WHERE subject_key = 'contact:telegram' AND LOWER(content) = ?1 \
             AND valid_until IS NULL AND superseded_by IS NULL LIMIT 1",
        )
        .bind(&normalized)
        .fetch_optional(pool)
        .await?;

        if let Some(target_person_id) = matched_person {
            if target_person_id != tg_person_id {
                merge_person_records(pool, &target_person_id, tg_person_id).await?;
            }
            sqlx::query(
                "INSERT INTO identity_links (person_id, tg_user_id, method, confidence, status, created_at) \
                 VALUES (?1, ?2, 'exact_contact', 0.98, 'confirmed', ?3)",
            )
            .bind(&target_person_id)
            .bind(tg_user_id)
            .bind(now_iso())
            .execute(pool)
            .await?;

            return Ok(LinkOutcome::Confirmed {
                canonical_person_id: target_person_id,
                method: "exact_contact",
                confidence: 0.98,
            });
        }
    }

    // 3. Уровень 3 — вероятностный Pattern Matching по активным веб-сессиям (защитный порог >= 0.92)
    let lookback = (Utc::now() - Duration::days(cfg.pattern_match_lookback_days.max(1)))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let candidates = sqlx::query(
        "SELECT DISTINCT u.person_id FROM users u \
         WHERE u.channel = 'web' AND u.last_seen_at >= ?1 AND u.person_id != ?2 \
         AND NOT EXISTS (SELECT 1 FROM users u2 WHERE u2.person_id = u.person_id AND u2.channel = 'telegram')",
    )
    .bind(&lookback)
    .bind(tg_person_id)
    .fetch_all(pool)
    .await?;

    let mut best_candidate: Option<(String, f32)> = None;
    for row in candidates {
        let cand_pid: String = row.try_get("person_id")?;
        let msgs: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM messages WHERE person_id = ?1 AND role = 'user' ORDER BY id DESC LIMIT 15",
        )
        .bind(&cand_pid)
        .fetch_all(pool)
        .await?;
        let corpus = msgs.join(" ");
        let score = compute_stylometry_similarity(incoming_text, &corpus);
        if best_candidate.as_ref().is_none_or(|(_, s)| score > *s) {
            best_candidate = Some((cand_pid, score));
        }
    }

    if let Some((cand_pid, score)) = best_candidate {
        if score >= cfg.auto_link_threshold {
            merge_person_records(pool, &cand_pid, tg_person_id).await?;
            sqlx::query(
                "INSERT INTO identity_links (person_id, tg_user_id, method, confidence, status, created_at) \
                 VALUES (?1, ?2, 'pattern_match', ?3, 'confirmed', ?4)",
            )
            .bind(&cand_pid)
            .bind(tg_user_id)
            .bind(f64::from(score))
            .bind(now_iso())
            .execute(pool)
            .await?;

            return Ok(LinkOutcome::Confirmed {
                canonical_person_id: cand_pid,
                method: "pattern_match",
                confidence: score,
            });
        } else if score >= cfg.soft_recognize_threshold {
            return Ok(LinkOutcome::SoftCandidate {
                candidate_person_id: cand_pid,
                score,
            });
        }
    }

    Ok(LinkOutcome::NotMatched)
}

/// Атомарное слияние дублирующегося профиля `secondary_person_id` в канонический `primary_person_id`.
pub async fn merge_person_records(
    pool: &SqlitePool,
    primary_person_id: &str,
    secondary_person_id: &str,
) -> CoreResult<()> {
    if primary_person_id == secondary_person_id {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    merge_person_records_in_tx(&mut tx, primary_person_id, secondary_person_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Слияние внутри уже открытой транзакции: используется и при подтверждении кода устройства.
async fn merge_person_records_in_tx(
    tx: &mut sqlx::SqliteConnection,
    primary_person_id: &str,
    secondary_person_id: &str,
) -> CoreResult<()> {
    let now = now_iso();

    sqlx::query("UPDATE users SET person_id = ?1 WHERE person_id = ?2")
        .bind(primary_person_id)
        .bind(secondary_person_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("UPDATE messages SET person_id = ?1 WHERE person_id = ?2")
        .bind(primary_person_id)
        .bind(secondary_person_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("UPDATE memory_items SET person_id = ?1 WHERE person_id = ?2")
        .bind(primary_person_id)
        .bind(secondary_person_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("UPDATE persons SET updated_at = ?1 WHERE id = ?2")
        .bind(&now)
        .bind(primary_person_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("DELETE FROM persons WHERE id = ?1")
        .bind(secondary_person_id)
        .execute(&mut *tx)
        .await?;

    Ok(())
}

/// Выпустить короткий 15-минутный код `DEV-XXXX-XXXX` для объединения нескольких браузерных устройств.
pub async fn create_device_link_code(
    pool: &SqlitePool,
    person_id: &str,
    web_user_id: &str,
) -> CoreResult<LinkCodeResponse> {
    let code = generate_device_code_str();
    let now = Utc::now();
    let expires = now + Duration::minutes(15);
    let now_s = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let exp_s = expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    sqlx::query(
        "INSERT INTO identity_links (person_id, web_user_id, link_code, method, confidence, status, expires_at, created_at) \
         VALUES (?1, ?2, ?3, 'invite_code', 1.0, 'pending', ?4, ?5)",
    )
    .bind(person_id)
    .bind(web_user_id)
    .bind(&code)
    .bind(&exp_s)
    .bind(&now_s)
    .execute(pool)
    .await?;

    Ok(LinkCodeResponse {
        link_code: code,
        deep_link_url: String::new(),
        expires_at: exp_s,
    })
}

/// Привязать текущую веб-сессию (`current_person_id`) к профилю владельца кода `DEV-XXXX-XXXX`.
pub async fn claim_device_link_code(
    pool: &SqlitePool,
    current_person_id: &str,
    raw_code: &str,
) -> CoreResult<String> {
    let code = parse_device_code(raw_code)?;
    let now_s = now_iso();
    let mut tx = pool.begin().await?;

    let row = sqlx::query(
        "SELECT id, person_id, expires_at FROM identity_links \
         WHERE link_code = ?1 AND status = 'pending'",
    )
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| CoreError::IdentityLink("код не найден или уже использован".into()))?;

    let link_id: i64 = row.try_get("id")?;
    let target_person_id: String = row.try_get("person_id")?;
    let expires_at: Option<String> = row.try_get("expires_at")?;

    if let Some(exp) = expires_at
        && exp < now_s
    {
        sqlx::query(
            "UPDATE identity_links SET status = 'rejected' WHERE id = ?1 AND status = 'pending'",
        )
        .bind(link_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(CoreError::IdentityLink("срок действия кода истёк".into()));
    }

    // Условное обновление закрывает гонку двух устройств с одним кодом.
    let claimed = sqlx::query(
        "UPDATE identity_links SET status = 'confirmed' WHERE id = ?1 AND status = 'pending'",
    )
    .bind(link_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if claimed == 0 {
        return Err(CoreError::IdentityLink("код уже использован".into()));
    }

    if target_person_id != current_person_id {
        merge_person_records_in_tx(&mut tx, &target_person_id, current_person_id).await?;
    }

    tx.commit().await?;
    Ok(target_person_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations");
        pool
    }

    async fn insert_web_profile(pool: &SqlitePool, person_id: &str, user_id: &str) {
        let now = now_iso();
        sqlx::query("INSERT INTO persons (id, created_at, updated_at) VALUES (?1, ?2, ?2)")
            .bind(person_id)
            .bind(&now)
            .execute(pool)
            .await
            .expect("person");
        sqlx::query(
            "INSERT INTO users (id, person_id, channel, external_id, created_at, last_seen_at) \
             VALUES (?1, ?2, 'web', ?3, ?4, ?4)",
        )
        .bind(user_id)
        .bind(person_id)
        .bind(format!("web-{user_id}"))
        .bind(&now)
        .execute(pool)
        .await
        .expect("user");
    }

    #[test]
    fn generates_and_extracts_invite_codes() {
        let code = generate_invite_code_str();
        assert_eq!(code.len(), 12);
        assert!(code.starts_with("TG-"));

        let text = format!("Привет! Я с сайта, вот мой код: {} :)", code.to_lowercase());
        assert_eq!(extract_invite_code(&text).as_deref(), Some(code.as_str()));
    }

    #[test]
    fn generates_and_validates_device_codes() {
        let code = generate_device_code_str();
        assert_eq!(code.len(), 13);
        assert!(code.starts_with(DEV_CODE_PREFIX));
        assert_eq!(code.as_bytes()[8], b'-');
        assert!(
            code[4..8]
                .bytes()
                .chain(code[9..13].bytes())
                .all(|b| CODE_ALPHABET.contains(&b))
        );
        assert_eq!(
            parse_device_code(&format!(" {code} ")).expect("valid code"),
            code
        );
        assert_eq!(
            parse_device_code(&code.to_lowercase()).expect("lowercase"),
            code
        );
        assert!(parse_device_code("DEV-IIII-IIII").is_err());
        assert!(parse_device_code("DEV-1234").is_err());
        assert!(parse_device_code("TG-ABCD-EFGH").is_err());
    }

    #[tokio::test]
    async fn device_code_links_once_and_merges_profile() {
        let pool = test_pool().await;
        insert_web_profile(&pool, "p-owner", "u-owner").await;
        insert_web_profile(&pool, "p-second", "u-second").await;

        let link = create_device_link_code(&pool, "p-owner", "u-owner")
            .await
            .expect("create");
        assert!(link.link_code.starts_with("DEV-"));
        assert_eq!(link.link_code.len(), 13);

        let canonical = claim_device_link_code(&pool, "p-second", &link.link_code)
            .await
            .expect("claim");
        assert_eq!(canonical, "p-owner");

        let moved: String = sqlx::query_scalar("SELECT person_id FROM users WHERE id = 'u-second'")
            .fetch_one(&pool)
            .await
            .expect("moved user");
        assert_eq!(moved, "p-owner");

        let status: String =
            sqlx::query_scalar("SELECT status FROM identity_links WHERE link_code = ?1")
                .bind(&link.link_code)
                .fetch_one(&pool)
                .await
                .expect("link status");
        assert_eq!(status, "confirmed");
        assert!(
            claim_device_link_code(&pool, "p-second", &link.link_code)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn expired_device_code_is_rejected() {
        let pool = test_pool().await;
        insert_web_profile(&pool, "p-owner", "u-owner").await;
        let link = create_device_link_code(&pool, "p-owner", "u-owner")
            .await
            .expect("create");
        sqlx::query("UPDATE identity_links SET expires_at = ?1 WHERE link_code = ?2")
            .bind("2020-01-01T00:00:00.000Z")
            .bind(&link.link_code)
            .execute(&pool)
            .await
            .expect("expire");

        assert!(
            claim_device_link_code(&pool, "p-owner", &link.link_code)
                .await
                .is_err()
        );
        let status: String =
            sqlx::query_scalar("SELECT status FROM identity_links WHERE link_code = ?1")
                .bind(&link.link_code)
                .fetch_one(&pool)
                .await
                .expect("link status");
        assert_eq!(status, "rejected");
    }
}
