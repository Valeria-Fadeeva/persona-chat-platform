// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Карточки контактов (`contact_cards`), проактивный календарь (`calendar_events`)
//! и генерация файлов vCard 4.0 (`.vcf`) и iCalendar 2.0 (`.ics`).

use chrono::{DateTime, Duration, Utc};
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
        "SELECT person_id, full_name, telegram_username, phone, email, city, timezone, interests_json, notes, updated_at \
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
        "INSERT INTO contact_cards (person_id, full_name, telegram_username, phone, email, city, timezone, interests_json, notes, updated_at) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
ON CONFLICT(person_id) DO UPDATE SET \
full_name = COALESCE(excluded.full_name, contact_cards.full_name), \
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
    if let Some(ref tg) = card.telegram_username {
        let clean_tg = tg.trim().trim_start_matches('@');
        if !clean_tg.is_empty() {
            lines.push(format!(
                "IMPP:tg://resolve?domain={}",
                escape_dav_text(clean_tg)
            ));
            lines.push(format!(
                "X-SOCIALPROFILE;TYPE=telegram:t.me{}",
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

/// Сгенерировать событие календаря в формате RFC 5545 (iCalendar 2.0).
pub fn render_ics(event: &CalendarEvent) -> String {
    let dt_start = DateTime::<Utc>::from_timestamp(event.trigger_at, 0).unwrap_or_else(Utc::now);
    let dt_end = dt_start + Duration::minutes(30);
    let dt_stamp = Utc::now();
    let fmt = "%Y%m%dT%H%M%SZ";
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Melawy//PersonaChatPlatform//RU".to_string(),
        "CALSCALE:GREGORIAN".to_string(),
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
    lines.push("END:VCALENDAR".to_string());
    format!("{}\r\n", lines.join("\r\n"))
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
}
