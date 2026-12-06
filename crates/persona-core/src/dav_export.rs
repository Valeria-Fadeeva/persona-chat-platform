// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Карточки контактов (`contact_cards`), проактивный календарь (`calendar_events`)
//! и генерация файлов vCard 4.0 (`.vcf`) и iCalendar 2.0 (`.ics`).

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Row, sqlite::SqlitePool};
use uuid::Uuid;

use crate::{
    db::now_iso,
    error::{CoreError, CoreResult},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactCard {
    pub person_id: String,
    pub full_name: Option<String>,
    pub birth_date: Option<String>,
    pub telegram_username: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub city: Option<String>,
    pub timezone: String,
    pub interests: Vec<String>,
    pub notes: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarEventType {
    FollowupPing,
    SharedMeeting,
    OwnerReminder,
}

impl CalendarEventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FollowupPing => "followup_ping",
            Self::SharedMeeting => "shared_meeting",
            Self::OwnerReminder => "owner_reminder",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "shared_meeting" => Self::SharedMeeting,
            "owner_reminder" => Self::OwnerReminder,
            _ => Self::FollowupPing,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub id: String,
    pub person_id: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub event_type: CalendarEventType,
    pub trigger_at: i64,
    pub status: String,
    pub context_hint: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewCalendarEvent<'a> {
    pub person_id: Option<&'a str>,
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub event_type: CalendarEventType,
    pub trigger_at: i64,
    pub context_hint: Option<&'a str>,
}

/// Получить карточку контакта по `person_id` (или собрать базовую из `persons` / `users`, если карточки ещё нет).
pub async fn get_or_build_contact_card(
    pool: &SqlitePool,
    person_id: &str,
    default_timezone: &str,
) -> CoreResult<ContactCard> {
    if let Some(row) = sqlx::query(
        "SELECT person_id, full_name, birth_date, telegram_username, phone, email, city, timezone, interests_json, notes, updated_at \
FROM contact_cards WHERE person_id = ?1",
    )
        .bind(person_id)
        .fetch_optional(pool)
        .await?
        {
            let interests_raw: String = row.try_get("interests_json")?;
            let interests: Vec<String> = serde_json::from_str(&interests_raw).unwrap_or_default();
            return Ok(ContactCard {
                person_id: row.try_get("person_id")?,
                full_name: row.try_get("full_name")?,
                birth_date: row.try_get("birth_date")?,
                telegram_username: row.try_get("telegram_username")?,
                phone: row.try_get("phone")?,
                email: row.try_get("email")?,
                city: row.try_get("city")?,
                timezone: row.try_get("timezone")?,
                interests,
                notes: row.try_get("notes")?,
                updated_at: row.try_get("updated_at")?,
            });
        }

    let person_row = sqlx::query("SELECT canonical_name, notes FROM persons WHERE id = ?1")
        .bind(person_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| CoreError::Config(format!("персона '{person_id}' не найдена")))?;

    let tg_username: Option<String> = sqlx::query_scalar(
        "SELECT tg_username FROM users WHERE person_id = ?1 AND tg_username IS NOT NULL LIMIT 1",
    )
    .bind(person_id)
    .fetch_optional(pool)
    .await?
    .flatten();

    Ok(ContactCard {
        person_id: person_id.to_string(),
        full_name: person_row.try_get("canonical_name")?,
        birth_date: None,
        telegram_username: tg_username,
        phone: None,
        email: None,
        city: None,
        timezone: default_timezone.to_string(),
        interests: Vec::new(),
        notes: person_row.try_get("notes")?,
        updated_at: now_iso(),
    })
}

/// Создать или обновить карточку контакта, объединяя интересы без дубликатов.
pub async fn upsert_contact_card(pool: &SqlitePool, card: &ContactCard) -> CoreResult<()> {
    let existing = sqlx::query("SELECT interests_json FROM contact_cards WHERE person_id = ?1")
        .bind(&card.person_id)
        .fetch_optional(pool)
        .await?;

    let mut merged_interests: Vec<String> = if let Some(row) = existing {
        let raw: String = row.try_get("interests_json")?;
        serde_json::from_str(&raw).unwrap_or_default()
    } else {
        Vec::new()
    };

    for item in &card.interests {
        let clean = item.trim();
        if !clean.is_empty()
            && !merged_interests
                .iter()
                .any(|existing_item| existing_item.eq_ignore_ascii_case(clean))
        {
            merged_interests.push(clean.to_string());
        }
    }

    let interests_json = serde_json::to_string(&merged_interests)
        .map_err(|e| CoreError::Config(format!("ошибка сериализации интересов: {e}")))?;
    let now = now_iso();

    sqlx::query(
        "INSERT INTO contact_cards (person_id, full_name, birth_date, telegram_username, phone, email, city, timezone, interests_json, notes, updated_at) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
ON CONFLICT(person_id) DO UPDATE SET \
full_name = COALESCE(excluded.full_name, contact_cards.full_name), \
birth_date = COALESCE(excluded.birth_date, contact_cards.birth_date), \
telegram_username = COALESCE(excluded.telegram_username, contact_cards.telegram_username), \
phone = COALESCE(excluded.phone, contact_cards.phone), \
email = COALESCE(excluded.email, contact_cards.email), \
city = COALESCE(excluded.city, contact_cards.city), \
timezone = excluded.timezone, \
interests_json = excluded.interests_json, \
notes = COALESCE(excluded.notes, contact_cards.notes), \
updated_at = excluded.updated_at",
    )
    .bind(&card.person_id)
    .bind(&card.full_name)
    .bind(&card.birth_date)
    .bind(&card.telegram_username)
    .bind(&card.phone)
    .bind(&card.email)
    .bind(&card.city)
    .bind(&card.timezone)
    .bind(&interests_json)
    .bind(&card.notes)
    .bind(&now)
    .execute(pool)
    .await?;

    Ok(())
}

/// Полная замена карточки контакта данными администратора (`null` очищает поле).
pub async fn update_contact_card(pool: &SqlitePool, card: &ContactCard) -> CoreResult<()> {
    let mut interests = Vec::with_capacity(card.interests.len());
    for item in &card.interests {
        let clean = item.trim();
        if !clean.is_empty()
            && !interests
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(clean))
        {
            interests.push(clean.to_string());
        }
    }
    let interests_json = serde_json::to_string(&interests)
        .map_err(|e| CoreError::Config(format!("ошибка сериализации интересов: {e}")))?;
    let now = now_iso();

    sqlx::query(
        "INSERT INTO contact_cards (person_id, full_name, birth_date, telegram_username, phone, email, city, timezone, interests_json, notes, updated_at) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
ON CONFLICT(person_id) DO UPDATE SET \
full_name = excluded.full_name, \
birth_date = excluded.birth_date, \
telegram_username = excluded.telegram_username, \
phone = excluded.phone, \
email = excluded.email, \
city = excluded.city, \
timezone = excluded.timezone, \
interests_json = excluded.interests_json, \
notes = excluded.notes, \
updated_at = excluded.updated_at",
    )
    .bind(&card.person_id)
    .bind(&card.full_name)
    .bind(&card.birth_date)
    .bind(&card.telegram_username)
    .bind(&card.phone)
    .bind(&card.email)
    .bind(&card.city)
    .bind(&card.timezone)
    .bind(&interests_json)
    .bind(&card.notes)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Создать новое событие или проактивное напоминание в календаре.
pub async fn create_calendar_event(
    pool: &SqlitePool,
    event: &NewCalendarEvent<'_>,
) -> CoreResult<CalendarEvent> {
    let id = Uuid::now_v7().to_string();
    let created_at = now_iso();

    sqlx::query(
        "INSERT INTO calendar_events (id, person_id, title, description, event_type, trigger_at, status, context_hint, created_at) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8)",
    )
    .bind(&id)
    .bind(event.person_id)
    .bind(event.title)
    .bind(event.description)
    .bind(event.event_type.as_str())
    .bind(event.trigger_at)
    .bind(event.context_hint)
    .bind(&created_at)
    .execute(pool)
    .await?;

    Ok(CalendarEvent {
        id,
        person_id: event.person_id.map(str::to_owned),
        title: event.title.to_string(),
        description: event.description.map(str::to_owned),
        event_type: event.event_type,
        trigger_at: event.trigger_at,
        status: "pending".to_string(),
        context_hint: event.context_hint.map(str::to_owned),
        created_at,
    })
}

/// Получить событие календаря по идентификатору.
pub async fn get_calendar_event(
    pool: &SqlitePool,
    event_id: &str,
) -> CoreResult<Option<CalendarEvent>> {
    let Some(row) = sqlx::query(
        "SELECT id, person_id, title, description, event_type, trigger_at, status, context_hint, created_at \
FROM calendar_events WHERE id = ?1",
    )
    .bind(event_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };

    Ok(Some(CalendarEvent {
        id: row.try_get("id")?,
        person_id: row.try_get("person_id")?,
        title: row.try_get("title")?,
        description: row.try_get("description")?,
        event_type: CalendarEventType::from_db(&row.try_get::<String, _>("event_type")?),
        trigger_at: row.try_get("trigger_at")?,
        status: row.try_get("status")?,
        context_hint: row.try_get("context_hint")?,
        created_at: row.try_get("created_at")?,
    }))
}

/// Выбрать все ожидающие события календаря с `trigger_at <= now_ts`.
pub async fn fetch_due_calendar_events(
    pool: &SqlitePool,
    now_ts: i64,
    limit: i64,
) -> CoreResult<Vec<CalendarEvent>> {
    let rows = sqlx::query(
        "SELECT id, person_id, title, description, event_type, trigger_at, status, context_hint, created_at \
FROM calendar_events WHERE status = 'pending' AND trigger_at <= ?1 \
ORDER BY trigger_at ASC LIMIT ?2",
    )
    .bind(now_ts)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(CalendarEvent {
            id: row.try_get("id")?,
            person_id: row.try_get("person_id")?,
            title: row.try_get("title")?,
            description: row.try_get("description")?,
            event_type: CalendarEventType::from_db(&row.try_get::<String, _>("event_type")?),
            trigger_at: row.try_get("trigger_at")?,
            status: row.try_get("status")?,
            context_hint: row.try_get("context_hint")?,
            created_at: row.try_get("created_at")?,
        });
    }
    Ok(out)
}

/// Обновить статус события (`triggered`, `cancelled`, `skipped`).
pub async fn set_calendar_event_status(
    pool: &SqlitePool,
    event_id: &str,
    status: &str,
) -> CoreResult<()> {
    sqlx::query("UPDATE calendar_events SET status = ?1 WHERE id = ?2")
        .bind(status)
        .bind(event_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Перенести trigger_at (например, при попадании в ночное окно тишины).
pub async fn reschedule_calendar_event(
    pool: &SqlitePool,
    event_id: &str,
    new_trigger_at: i64,
) -> CoreResult<()> {
    sqlx::query("UPDATE calendar_events SET trigger_at = ?1 WHERE id = ?2")
        .bind(new_trigger_at)
        .bind(event_id)
        .execute(pool)
        .await?;
    Ok(())
}

fn escape_dav_text(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\r', "")
        .replace('\n', "\\n")
}

/// Сгенерировать стандартную карточку контакта в формате RFC 6350 (vCard 4.0).
pub fn render_vcard(card: &ContactCard) -> String {
    let display_name = card
        .full_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(card.telegram_username.as_deref())
        .unwrap_or("Контакт");
    let mut lines = vec![
        "BEGIN:VCARD".to_string(),
        "VERSION:4.0".to_string(),
        format!("UID:urn:uuid:{}", card.person_id),
        format!("FN:{}", escape_dav_text(display_name)),
    ];
    if let Some(ref birth) = card.birth_date
        && let Some(bday) = normalize_birth_date(birth)
    {
        lines.push(format!("BDAY:{bday}"));
    }
    if let Some(ref tg) = card.telegram_username {
        let clean_tg = tg.trim().trim_start_matches('@');
        if !clean_tg.is_empty() {
            lines.push(format!(
                "IMPP:tg://resolve?domain={}",
                escape_dav_text(clean_tg)
            ));
            lines.push(format!(
                "X-SOCIALPROFILE;TYPE=telegram:https://t.me/{}",
                escape_dav_text(clean_tg)
            ));
        }
    }
    if let Some(ref phone) = card.phone
        && !phone.trim().is_empty()
    {
        lines.push(format!("TEL;TYPE=cell:{}", escape_dav_text(phone.trim())));
    }
    if let Some(ref email) = card.email
        && !email.trim().is_empty()
    {
        lines.push(format!("EMAIL;TYPE=home:{}", escape_dav_text(email.trim())));
    }
    if let Some(ref city) = card.city
        && !city.trim().is_empty()
    {
        lines.push(format!(
            "ADR;TYPE=home:;;;{};;;",
            escape_dav_text(city.trim())
        ));
    }
    if !card.timezone.trim().is_empty() {
        lines.push(format!("TZ:{}", escape_dav_text(card.timezone.trim())));
    }
    if !card.interests.is_empty() {
        let escaped_tags: Vec<String> = card.interests.iter().map(|i| escape_dav_text(i)).collect();
        lines.push(format!("CATEGORIES:{}", escaped_tags.join(",")));
    }
    if let Some(ref notes) = card.notes
        && !notes.trim().is_empty()
    {
        lines.push(format!("NOTE:{}", escape_dav_text(notes.trim())));
    }
    lines.push("END:VCARD".to_string());
    format!("{}\r\n", lines.join("\r\n"))
}

/// Нормализовать `YYYY-MM-DD` в `YYYYMMDD`, а `--MM-DD` в `--MMDD` (RFC 6350).
pub fn normalize_birth_date(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());

    if let Some(rest) = value.strip_prefix("--") {
        let (month, day) = rest.split_once('-')?;
        if month.len() != 2 || day.len() != 2 || !all_digits(month) || !all_digits(day) {
            return None;
        }
        NaiveDate::parse_from_str(&format!("2000-{month}-{day}"), "%Y-%m-%d").ok()?;
        return Some(format!("--{month}{day}"));
    }

    let (year, rest) = value.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    if year.len() != 4
        || month.len() != 2
        || day.len() != 2
        || !all_digits(year)
        || !all_digits(month)
        || !all_digits(day)
    {
        return None;
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
    Some(format!("{year}{month}{day}"))
}

fn vevent_lines(event: &CalendarEvent, dt_stamp: &DateTime<Utc>) -> Vec<String> {
    let dt_start = DateTime::<Utc>::from_timestamp(event.trigger_at, 0).unwrap_or_else(Utc::now);
    let dt_end = dt_start + Duration::minutes(30);
    let fmt = "%Y%m%dT%H%M%SZ";
    let mut lines = vec![
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}@persona.melawy.local", event.id),
        format!("DTSTAMP:{}", dt_stamp.format(fmt)),
        format!("DTSTART:{}", dt_start.format(fmt)),
        format!("DTEND:{}", dt_end.format(fmt)),
        format!("SUMMARY:{}", escape_dav_text(&event.title)),
    ];
    if let Some(ref desc) = event.description
        && !desc.trim().is_empty()
    {
        lines.push(format!("DESCRIPTION:{}", escape_dav_text(desc.trim())));
    }
    lines.push("END:VEVENT".to_string());
    lines
}

/// Сгенерировать событие календаря в формате RFC 5545 (iCalendar 2.0).
pub fn render_ics(event: &CalendarEvent) -> String {
    let dt_stamp = Utc::now();
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Melawy//PersonaChatPlatform//RU".to_string(),
        "CALSCALE:GREGORIAN".to_string(),
    ];
    lines.extend(vevent_lines(event, &dt_stamp));
    lines.push("END:VCALENDAR".to_string());
    format!("{}\r\n", lines.join("\r\n"))
}

/// Единый подписной календарь со всеми событиями для DAV-клиентов.
pub fn render_ics_feed(events: &[CalendarEvent]) -> String {
    let dt_stamp = Utc::now();
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Melawy//PersonaChatPlatform//RU".to_string(),
        "CALSCALE:GREGORIAN".to_string(),
    ];
    for event in events {
        lines.extend(vevent_lines(event, &dt_stamp));
    }
    lines.push("END:VCALENDAR".to_string());
    format!("{}\r\n", lines.join("\r\n"))
}

/// Единая адресная книга со всеми контактами для DAV-клиентов.
pub fn render_vcf_bundle(cards: &[ContactCard]) -> String {
    let mut out = String::new();
    for card in cards {
        out.push_str(&render_vcard(card));
    }
    out
}

/// Собеседник для административной панели: карточка, режим и канальные аккаунты.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminContact {
    pub person_id: String,
    pub canonical_name: Option<String>,
    pub full_name: Option<String>,
    pub birth_date: Option<String>,
    pub telegram_username: Option<String>,
    pub tg_external_id: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub city: Option<String>,
    pub timezone: Option<String>,
    pub interests: Vec<String>,
    pub notes: Option<String>,
    pub detected_gender: String,
    pub interaction_mode: String,
    pub manual_pause_until: Option<i64>,
    pub last_seen_at: Option<String>,
}

/// Сфера колеса жизни.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WheelDomain {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub current_score: i64,
    pub target_score: i64,
    pub focus_note: Option<String>,
    pub sort_order: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewWheelDomain<'a> {
    pub title: &'a str,
    pub current_score: i64,
    pub target_score: i64,
    pub focus_note: Option<&'a str>,
}

/// Задача трекера.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifeTask {
    pub id: String,
    pub domain_id: Option<String>,
    pub title: String,
    pub details: Option<String>,
    pub due_at: Option<i64>,
    pub status: String,
    pub priority: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewLifeTask<'a> {
    pub title: &'a str,
    pub domain_id: Option<&'a str>,
    pub details: Option<&'a str>,
    pub due_at: Option<i64>,
    pub priority: i64,
}

/// Все персоны с данными карточек и режимом взаимодействия.
pub async fn list_all_contacts_with_modes(pool: &SqlitePool) -> CoreResult<Vec<AdminContact>> {
    let rows = sqlx::query(
        "SELECT p.id AS person_id, p.canonical_name, p.detected_gender, p.interaction_mode, p.manual_pause_until, \
                cc.full_name, cc.birth_date, cc.telegram_username, cc.phone, cc.email, cc.city, cc.timezone, \
                cc.interests_json, COALESCE(cc.notes, p.notes) AS notes, \
                (SELECT u.external_id FROM users u WHERE u.person_id = p.id AND u.channel = 'telegram' \
                 ORDER BY u.last_seen_at DESC LIMIT 1) AS tg_external_id, \
                (SELECT u.tg_username FROM users u WHERE u.person_id = p.id AND u.channel = 'telegram' \
                 AND u.tg_username IS NOT NULL ORDER BY u.last_seen_at DESC LIMIT 1) AS users_tg_username, \
                (SELECT MAX(u.last_seen_at) FROM users u WHERE u.person_id = p.id) AS last_seen_at \
         FROM persons p LEFT JOIN contact_cards cc ON cc.person_id = p.id \
         ORDER BY p.canonical_name COLLATE NOCASE, p.id",
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let interests_raw: Option<String> = row.try_get("interests_json")?;
        let interests: Vec<String> = interests_raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let card_tg: Option<String> = row.try_get("telegram_username")?;
        let users_tg: Option<String> = row.try_get("users_tg_username")?;
        out.push(AdminContact {
            person_id: row.try_get("person_id")?,
            canonical_name: row.try_get("canonical_name")?,
            full_name: row.try_get("full_name")?,
            birth_date: row.try_get("birth_date")?,
            telegram_username: card_tg.or(users_tg),
            tg_external_id: row.try_get("tg_external_id")?,
            phone: row.try_get("phone")?,
            email: row.try_get("email")?,
            city: row.try_get("city")?,
            timezone: row.try_get("timezone")?,
            interests,
            notes: row.try_get("notes")?,
            detected_gender: row.try_get("detected_gender")?,
            interaction_mode: row.try_get("interaction_mode")?,
            manual_pause_until: row.try_get("manual_pause_until")?,
            last_seen_at: row.try_get("last_seen_at")?,
        });
    }
    Ok(out)
}

/// Карточки всех персон для подписной адресной книги.
pub async fn list_all_contact_cards(
    pool: &SqlitePool,
    default_timezone: &str,
) -> CoreResult<Vec<ContactCard>> {
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT id FROM persons ORDER BY canonical_name COLLATE NOCASE, id")
            .fetch_all(pool)
            .await?;
    let mut out = Vec::with_capacity(ids.len());
    for person_id in ids {
        out.push(get_or_build_contact_card(pool, &person_id, default_timezone).await?);
    }
    Ok(out)
}

/// Все события календаря для админ-панели и подписного фида.
pub async fn list_calendar_events(pool: &SqlitePool) -> CoreResult<Vec<CalendarEvent>> {
    let rows = sqlx::query(
        "SELECT id, person_id, title, description, event_type, trigger_at, status, context_hint, created_at \
FROM calendar_events ORDER BY trigger_at DESC, id LIMIT 200",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(CalendarEvent {
            id: row.try_get("id")?,
            person_id: row.try_get("person_id")?,
            title: row.try_get("title")?,
            description: row.try_get("description")?,
            event_type: CalendarEventType::from_db(&row.try_get::<String, _>("event_type")?),
            trigger_at: row.try_get("trigger_at")?,
            status: row.try_get("status")?,
            context_hint: row.try_get("context_hint")?,
            created_at: row.try_get("created_at")?,
        });
    }
    Ok(out)
}

fn validate_score(value: i64) -> CoreResult<()> {
    if (1..=10).contains(&value) {
        Ok(())
    } else {
        Err(CoreError::Config(
            "оценка должна быть в диапазоне от 1 до 10".into(),
        ))
    }
}

fn map_wheel_domain(row: &sqlx::sqlite::SqliteRow) -> CoreResult<WheelDomain> {
    Ok(WheelDomain {
        id: row.try_get("id")?,
        slug: row.try_get("slug")?,
        title: row.try_get("title")?,
        current_score: row.try_get("current_score")?,
        target_score: row.try_get("target_score")?,
        focus_note: row.try_get("focus_note")?,
        sort_order: row.try_get("sort_order")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub async fn list_wheel_domains(pool: &SqlitePool) -> CoreResult<Vec<WheelDomain>> {
    let rows = sqlx::query(
        "SELECT id, slug, title, current_score, target_score, focus_note, sort_order, updated_at \
FROM life_wheel_domains ORDER BY sort_order, id",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(map_wheel_domain(&row)?);
    }
    Ok(out)
}

pub async fn create_wheel_domain(
    pool: &SqlitePool,
    new: &NewWheelDomain<'_>,
) -> CoreResult<WheelDomain> {
    validate_score(new.current_score)?;
    validate_score(new.target_score)?;
    let id = Uuid::now_v7().to_string();
    let slug = format!("custom-{id}");
    let sort_order: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM life_wheel_domains")
            .fetch_one(pool)
            .await?;
    let now = now_iso();
    sqlx::query(
        "INSERT INTO life_wheel_domains \
(id, slug, title, current_score, target_score, focus_note, sort_order, updated_at) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .bind(&id)
    .bind(&slug)
    .bind(new.title)
    .bind(new.current_score)
    .bind(new.target_score)
    .bind(new.focus_note)
    .bind(sort_order)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(WheelDomain {
        id,
        slug,
        title: new.title.to_string(),
        current_score: new.current_score,
        target_score: new.target_score,
        focus_note: new.focus_note.map(str::to_owned),
        sort_order,
        updated_at: now,
    })
}

pub async fn update_wheel_domain(
    pool: &SqlitePool,
    id: &str,
    title: &str,
    current_score: i64,
    target_score: i64,
    focus_note: Option<&str>,
) -> CoreResult<()> {
    validate_score(current_score)?;
    validate_score(target_score)?;
    sqlx::query(
        "UPDATE life_wheel_domains SET title = ?2, current_score = ?3, target_score = ?4, \
focus_note = ?5, updated_at = ?6 WHERE id = ?1",
    )
    .bind(id)
    .bind(title)
    .bind(current_score)
    .bind(target_score)
    .bind(focus_note)
    .bind(now_iso())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_wheel_domain(pool: &SqlitePool, id: &str) -> CoreResult<()> {
    sqlx::query("DELETE FROM life_wheel_domains WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

fn map_life_task(row: &sqlx::sqlite::SqliteRow) -> CoreResult<LifeTask> {
    Ok(LifeTask {
        id: row.try_get("id")?,
        domain_id: row.try_get("domain_id")?,
        title: row.try_get("title")?,
        details: row.try_get("details")?,
        due_at: row.try_get("due_at")?,
        status: row.try_get("status")?,
        priority: row.try_get("priority")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub async fn list_life_tasks(pool: &SqlitePool) -> CoreResult<Vec<LifeTask>> {
    let rows = sqlx::query(
        "SELECT id, domain_id, title, details, due_at, status, priority, created_at, updated_at \
FROM life_tasks ORDER BY priority, due_at, created_at DESC",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(map_life_task(&row)?);
    }
    Ok(out)
}

pub async fn create_life_task(pool: &SqlitePool, new: &NewLifeTask<'_>) -> CoreResult<LifeTask> {
    if !(1..=3).contains(&new.priority) {
        return Err(CoreError::Config(
            "приоритет должен быть в диапазоне от 1 до 3".into(),
        ));
    }
    if let Some(domain_id) = new.domain_id {
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM life_wheel_domains WHERE id = ?1")
                .bind(domain_id)
                .fetch_optional(pool)
                .await?;
        if exists.is_none() {
            return Err(CoreError::Config("сфера развития не найдена".into()));
        }
    }

    let id = Uuid::now_v7().to_string();
    let now = now_iso();
    sqlx::query(
        "INSERT INTO life_tasks \
(id, domain_id, title, details, due_at, status, priority, created_at, updated_at) \
VALUES (?1, ?2, ?3, ?4, ?5, 'todo', ?6, ?7, ?8)",
    )
    .bind(&id)
    .bind(new.domain_id)
    .bind(new.title)
    .bind(new.details)
    .bind(new.due_at)
    .bind(new.priority)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(LifeTask {
        id,
        domain_id: new.domain_id.map(str::to_owned),
        title: new.title.to_string(),
        details: new.details.map(str::to_owned),
        due_at: new.due_at,
        status: "todo".to_string(),
        priority: new.priority,
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn update_life_task(pool: &SqlitePool, id: &str, status: &str) -> CoreResult<()> {
    if !matches!(status, "todo" | "in_progress" | "done" | "archived") {
        return Err(CoreError::Config(format!(
            "неизвестный статус задачи: {status}"
        )));
    }
    sqlx::query("UPDATE life_tasks SET status = ?2, updated_at = ?3 WHERE id = ?1")
        .bind(id)
        .bind(status)
        .bind(now_iso())
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_life_task(pool: &SqlitePool, id: &str) -> CoreResult<()> {
    sqlx::query("DELETE FROM life_tasks WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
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
    #[test]
    fn renders_valid_vcard_and_ics() {
        let card = ContactCard {
            person_id: "01940000-0000-7000-8000-000000000001".into(),
            full_name: Some("Алексей, бегун".into()),
            birth_date: Some("1995-04-12".into()),
            telegram_username: Some("@alex_run".into()),
            phone: Some("+79001112233".into()),
            email: None,
            city: Some("Екатеринбург".into()),
            timezone: "Asia/Yekaterinburg".into(),
            interests: vec!["бег".into(), "марафон".into()],
            notes: Some("Готовится к полумарафону\nв выходные".into()),
            updated_at: "2026-12-06T06:00:00Z".into(),
        };
        let vcf = render_vcard(&card);
        assert!(vcf.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\n"));
        assert!(vcf.contains("FN:Алексей\\, бегун\r\n"));
        assert!(vcf.contains("IMPP:tg://resolve?domain=alex_run\r\n"));
        assert!(vcf.contains("CATEGORIES:бег,марафон\r\n"));
        assert!(vcf.contains("BDAY:19950412\r\n"));
        assert!(vcf.ends_with("END:VCARD\r\n"));
        let ev = CalendarEvent {
            id: "01940000-0000-7000-8000-000000000002".into(),
            person_id: Some(card.person_id),
            title: "Спросить про пробежку".into(),
            description: Some("Узнать как прошёл полумарафон".into()),
            event_type: CalendarEventType::FollowupPing,
            trigger_at: 1_796_562_000,
            status: "pending".into(),
            context_hint: None,
            created_at: "2026-12-06T06:00:00Z".into(),
        };
        let ics = render_ics(&ev);
        assert!(ics.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n"));
        assert!(ics.contains("SUMMARY:Спросить про пробежку\r\n"));
        assert!(ics.ends_with("END:VCALENDAR\r\n"));
    }
    #[tokio::test]
    async fn upserts_contact_and_schedules_events() {
        let pool = test_pool().await;
        let now = now_iso();
        sqlx::query("INSERT INTO persons (id, canonical_name, created_at, updated_at) VALUES ('p1', 'Иван', ?1, ?1)")
        .bind(&now)
        .execute(&pool)
        .await
        .expect("insert person");
        let card = ContactCard {
            person_id: "p1".into(),
            full_name: Some("Иван Петров".into()),
            birth_date: Some("1990-02-03".into()),
            telegram_username: Some("ivan_p".into()),
            phone: None,
            email: None,
            city: Some("Москва".into()),
            timezone: "Europe/Moscow".into(),
            interests: vec!["Rust".into(), "бег".into()],
            notes: None,
            updated_at: now,
        };
        upsert_contact_card(&pool, &card).await.expect("upsert");
        let loaded = get_or_build_contact_card(&pool, "p1", "Asia/Yekaterinburg")
            .await
            .expect("load");
        assert_eq!(loaded.city.as_deref(), Some("Москва"));
        assert_eq!(loaded.interests.len(), 2);
        let ev = create_calendar_event(
            &pool,
            &NewCalendarEvent {
                person_id: Some("p1"),
                title: "Пинг после забега",
                description: None,
                event_type: CalendarEventType::FollowupPing,
                trigger_at: 100,
                context_hint: Some("Пробежка в выходные"),
            },
        )
        .await
        .expect("create event");
        let due = fetch_due_calendar_events(&pool, 200, 10)
            .await
            .expect("due");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, ev.id);
        set_calendar_event_status(&pool, &ev.id, "triggered")
            .await
            .expect("mark triggered");
        let due_after = fetch_due_calendar_events(&pool, 200, 10)
            .await
            .expect("due after");
        assert!(due_after.is_empty());
    }
    #[test]
    fn renders_bday_and_feeds() {
        let mut card = ContactCard {
            person_id: "01940000-0000-7000-8000-000000000003".into(),
            full_name: Some("Ирина".into()),
            birth_date: Some("1995-04-12".into()),
            telegram_username: None,
            phone: None,
            email: None,
            city: None,
            timezone: "UTC".into(),
            interests: Vec::new(),
            notes: None,
            updated_at: "2026-12-06T06:00:00Z".into(),
        };
        assert!(render_vcard(&card).contains("BDAY:19950412\r\n"));
        card.birth_date = Some("--04-12".into());
        assert!(render_vcard(&card).contains("BDAY:--0412\r\n"));
        card.birth_date = Some("12.04.1995".into());
        assert!(!render_vcard(&card).contains("BDAY:"));

        let event = CalendarEvent {
            id: "01940000-0000-7000-8000-000000000004".into(),
            person_id: None,
            title: "Напоминание".into(),
            description: None,
            event_type: CalendarEventType::OwnerReminder,
            trigger_at: 1_796_562_000,
            status: "pending".into(),
            context_hint: None,
            created_at: "2026-12-06T06:00:00Z".into(),
        };
        let feed = render_ics_feed(&[event.clone(), event]);
        assert_eq!(feed.matches("BEGIN:VEVENT").count(), 2);
        assert_eq!(feed.matches("BEGIN:VCALENDAR").count(), 1);
        let bundle = render_vcf_bundle(&[card.clone(), card]);
        assert_eq!(bundle.matches("BEGIN:VCARD").count(), 2);
    }
    #[tokio::test]
    async fn lists_contacts_and_manages_wheel_and_tasks() {
        let pool = test_pool().await;
        let now = now_iso();
        sqlx::query("INSERT INTO persons (id, canonical_name, detected_gender, interaction_mode, created_at, updated_at) VALUES ('p2', 'Мария', 'female', 'soft_hold', ?1, ?1)")
        .bind(&now)
        .execute(&pool)
        .await
        .expect("insert person");
        sqlx::query("INSERT INTO users (id, person_id, channel, external_id, tg_username, created_at, last_seen_at) VALUES ('u2', 'p2', 'telegram', '777', 'maria_tg', ?1, ?1)")
        .bind(&now)
        .execute(&pool)
        .await
        .expect("insert telegram user");
        let card = ContactCard {
            person_id: "p2".into(),
            full_name: Some("Мария Иванова".into()),
            birth_date: Some("1990-02-03".into()),
            telegram_username: Some("maria_tg".into()),
            phone: None,
            email: None,
            city: None,
            timezone: "Europe/Moscow".into(),
            interests: vec!["живопись".into()],
            notes: None,
            updated_at: now,
        };
        update_contact_card(&pool, &card)
            .await
            .expect("update card");

        let contacts = list_all_contacts_with_modes(&pool).await.expect("contacts");
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].tg_external_id.as_deref(), Some("777"));
        assert_eq!(contacts[0].interaction_mode, "soft_hold");
        let cards = list_all_contact_cards(&pool, "UTC").await.expect("cards");
        assert_eq!(cards[0].birth_date.as_deref(), Some("1990-02-03"));

        let domain = create_wheel_domain(
            &pool,
            &NewWheelDomain {
                title: "Творчество",
                current_score: 4,
                target_score: 9,
                focus_note: Some("рисовать"),
            },
        )
        .await
        .expect("create domain");
        assert_eq!(domain.current_score, 4);
        update_wheel_domain(&pool, &domain.id, "Творчество", 6, 9, None)
            .await
            .expect("update domain");
        let domains = list_wheel_domains(&pool).await.expect("domains");
        assert!(
            domains
                .iter()
                .any(|d| d.id == domain.id && d.current_score == 6)
        );

        let task = create_life_task(
            &pool,
            &NewLifeTask {
                title: "Нарисовать эскиз",
                domain_id: Some(&domain.id),
                details: None,
                due_at: Some(100),
                priority: 1,
            },
        )
        .await
        .expect("create task");
        update_life_task(&pool, &task.id, "done")
            .await
            .expect("complete task");
        let tasks = list_life_tasks(&pool).await.expect("tasks");
        assert_eq!(tasks[0].status, "done");
        delete_life_task(&pool, &task.id)
            .await
            .expect("delete task");
        delete_wheel_domain(&pool, &domain.id)
            .await
            .expect("delete domain");
        assert!(
            list_life_tasks(&pool)
                .await
                .expect("tasks after")
                .is_empty()
        );
    }
}
