// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Уровни 2 и 3 — Криптографические сессии (`BLAKE3`), привязка к подсети /24 (/48),
//! хэшу `User-Agent` и валидация CSRF / Origin / Sec-Fetch-Site.

use std::net::IpAddr;

use chrono::{Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use sha2::Sha256;
use sqlx::{Row, sqlite::SqlitePool};
use uuid::Uuid;

use crate::error::{SecResult, SecurityError};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct VerifiedSession {
    pub session_id: String,
    pub user_id: String,
    pub person_id: String,
    pub trust_score: i32,
}

/// Нормализовать IP в подсеть `/24` (IPv4) или `/48` (IPv6) и вернуть BLAKE3-хэш.
pub fn hash_ip_subnet(ip: IpAddr) -> String {
    let subnet = match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
    };
    blake3::hash(subnet.as_bytes()).to_hex().to_string()
}

pub fn hash_str_blake3(val: &str) -> String {
    blake3::hash(val.as_bytes()).to_hex().to_string()
}

/// Выпустить токен сессии (возвращает `(сырой_токен_для_cookie, session_id)`).
pub async fn create_session(
    pool: &SqlitePool,
    user_id: &str,
    peer_ip: IpAddr,
    user_agent: &str,
    ttl_hours: i64,
) -> SecResult<(String, String)> {
    let mut raw_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut raw_bytes);
    let raw_token = hex::encode(raw_bytes);
    let token_hash = hash_str_blake3(&raw_token);

    let session_id = Uuid::now_v7().to_string();
    let ip_subnet = hash_ip_subnet(peer_ip);
    let ua_hash = hash_str_blake3(user_agent);
    let now = Utc::now();
    let expires = now + Duration::hours(ttl_hours.max(1));

    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, ip_subnet, user_agent_hash, created_at, expires_at, revoked) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
    )
    .bind(&session_id)
    .bind(user_id)
    .bind(&token_hash)
    .bind(&ip_subnet)
    .bind(&ua_hash)
    .bind(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    .bind(expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    .execute(pool)
    .await?;

    Ok((raw_token, session_id))
}

/// Проверить токен сессии из Cookie с контролем подсети IP, `User-Agent` и бана пользователя.
pub async fn verify_session(
    pool: &SqlitePool,
    raw_token: &str,
    peer_ip: IpAddr,
    user_agent: &str,
) -> SecResult<VerifiedSession> {
    let token_hash = hash_str_blake3(raw_token);
    let row = sqlx::query(
        "SELECT s.id, s.user_id, s.ip_subnet, s.user_agent_hash, s.expires_at, s.revoked, \
                u.person_id, u.trust_score, u.is_banned \
         FROM sessions s JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = ?1",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| SecurityError::InvalidSession("сессия не найдена".into()))?;

    let revoked: i64 = row.try_get("revoked")?;
    let is_banned: i64 = row.try_get("is_banned")?;
    if revoked != 0 || is_banned != 0 {
        return Err(SecurityError::InvalidSession(
            "сессия отозвана или пользователь заблокирован".into(),
        ));
    }

    let expires_at: String = row.try_get("expires_at")?;
    let now_s = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if expires_at < now_s {
        return Err(SecurityError::InvalidSession(
            "срок действия сессии истёк".into(),
        ));
    }

    let db_subnet: String = row.try_get("ip_subnet")?;
    let db_ua: String = row.try_get("user_agent_hash")?;
    if db_subnet != hash_ip_subnet(peer_ip) || db_ua != hash_str_blake3(user_agent) {
        return Err(SecurityError::InvalidSession(
            "несовпадение подсети или User-Agent сессии".into(),
        ));
    }

    Ok(VerifiedSession {
        session_id: row.try_get("id")?,
        user_id: row.try_get("user_id")?,
        person_id: row.try_get("person_id")?,
        trust_score: row.try_get("trust_score")?,
    })
}

/// Выпустить HMAC-SHA256 CSRF-токен для сессии.
pub fn issue_csrf_token(secret: &[u8], session_id: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret)
        .unwrap_or_else(|_| HmacSha256::new_from_slice(b"fallback-csrf-key").expect("valid key"));
    mac.update(session_id.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn verify_csrf_token(secret: &[u8], session_id: &str, token: &str) -> SecResult<()> {
    let expected = issue_csrf_token(secret, session_id);
    if expected != token.trim() {
        return Err(SecurityError::CsrfViolation(
            "недействительный X-CSRF-Token".into(),
        ));
    }
    Ok(())
}

/// Проверить `Origin` и `Sec-Fetch-Site` для защиты от межсайтовых атак.
pub fn verify_origin_headers(
    origin: Option<&str>,
    sec_fetch_site: Option<&str>,
    allowed_origin: &str,
) -> SecResult<()> {
    if let Some(sfs) = sec_fetch_site {
        let s = sfs.trim().to_ascii_lowercase();
        if s != "same-origin" && s != "none" {
            return Err(SecurityError::CsrfViolation(format!(
                "недопустимый Sec-Fetch-Site: {s}"
            )));
        }
    }
    if let Some(orig) = origin {
        let o = orig.trim().trim_end_matches('/');
        let allowed = allowed_origin.trim().trim_end_matches('/');
        // Разрешаем также локальный loopback для разработки
        let is_local = o.starts_with("http://127.0.0.1:") || o.starts_with("http://localhost:");
        if o != allowed && !is_local {
            return Err(SecurityError::CsrfViolation(format!(
                "недопустимый Origin: {o}"
            )));
        }
    }
    Ok(())
}
