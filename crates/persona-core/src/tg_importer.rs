// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Идемпотентный импорт экспорта Telegram (`result.json` и `.jsonl`) в SQLite WAL
//! с нейтральной LLM-фильтрацией фактов в `contact_cards`, `memory_items` и `MemoryHub`.

use std::{fs, path::Path};

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::sqlite::SqlitePool;

use crate::{
    config::AppConfig,
    dav_export::{ContactCard, get_or_build_contact_card, upsert_contact_card},
    db::{ChannelKind, NewMessage, get_or_create_user, insert_message, now_iso},
    error::{CoreError, CoreResult},
    llm_client::LlmClient,
    memory_clients::{MemoryHub, RetainTask},
    output_guard::strip_thoughts_and_roleplay,
    telegram_state::{InteractionMode, set_interaction_mode},
    text::truncate_chars,
    weibull::Veracity,
};

#[derive(Debug, Clone)]
pub struct ImportedMessage {
    pub external_msg_id: i64,
    pub sender_external_id: String,
    pub sender_name: Option<String>,
    pub is_from_owner: bool,
    pub text: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportStats {
    pub person_id: String,
    pub imported_messages: usize,
    pub skipped_duplicates: usize,
    pub extracted_facts: usize,
}

#[derive(Debug, Deserialize, Default)]
struct LlmExtractedProfile {
    #[serde(default)]
    full_name: Option<String>,
    #[serde(default)]
    city: Option<String>,
    #[serde(default)]
    interests: Vec<String>,
    #[serde(default)]
    facts: Vec<String>,
    #[serde(default)]
    notes: Option<String>,
}

fn flatten_tg_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.as_str()),
                Value::Object(map) => map.get("text").and_then(Value::as_str),
                _ => None,
            })
            .collect::<String>()
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

fn parse_tg_timestamp(obj: &serde_json::Map<String, Value>) -> DateTime<Utc> {
    if let Some(unix_str) = obj.get("date_unixtime").and_then(Value::as_str)
        && let Ok(ts) = unix_str.parse::<i64>()
        && let Some(dt) = DateTime::from_timestamp(ts, 0)
    {
        return dt;
    }
    if let Some(unix_num) = obj.get("date_unixtime").and_then(Value::as_i64)
        && let Some(dt) = DateTime::from_timestamp(unix_num, 0)
    {
        return dt;
    }
    if let Some(iso) = obj.get("date").and_then(Value::as_str) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(iso) {
            return dt.with_timezone(&Utc);
        }
        if let Ok(naive) = NaiveDateTime::parse_from_str(iso, "%Y-%m-%dT%H:%M:%S") {
            return Utc.from_utc_datetime(&naive);
        }
    }
    Utc::now()
}

fn normalize_tg_peer_id(raw: &str) -> String {
    raw.trim()
        .strip_prefix("user")
        .or_else(|| raw.trim().strip_prefix("channel"))
        .or_else(|| raw.trim().strip_prefix("chat"))
        .unwrap_or(raw.trim())
        .to_string()
}

fn parse_message_object(
    obj: &serde_json::Map<String, Value>,
    owner_tg_id: &str,
) -> Option<ImportedMessage> {
    let msg_type = obj.get("type").and_then(Value::as_str).unwrap_or("message");
    if msg_type != "message" {
        return None;
    }
    let text = flatten_tg_text(obj.get("text"));
    if text.is_empty() {
        return None;
    }
    let external_msg_id = obj.get("id").and_then(Value::as_i64)?;
    let raw_from_id = obj
        .get("from_id")
        .and_then(Value::as_str)
        .map(normalize_tg_peer_id)
        .unwrap_or_default();
    if raw_from_id.is_empty() {
        return None;
    }
    let sender_name = obj
        .get("from")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let is_from_owner = !owner_tg_id.is_empty() && raw_from_id == owner_tg_id;

    Some(ImportedMessage {
        external_msg_id,
        sender_external_id: raw_from_id,
        sender_name,
        is_from_owner,
        text,
        timestamp: parse_tg_timestamp(obj),
    })
}

/// Разобрать экспорт Telegram Desktop (`result.json`) или построчный `.jsonl`.
pub fn parse_telegram_export(raw: &str, owner_tg_id: &str) -> CoreResult<Vec<ImportedMessage>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if let Ok(root) = serde_json::from_str::<Value>(trimmed) {
        let mut out = Vec::new();
        if let Some(messages) = root.get("messages").and_then(Value::as_array) {
            for item in messages {
                if let Some(obj) = item.as_object()
                    && let Some(msg) = parse_message_object(obj, owner_tg_id)
                {
                    out.push(msg);
                }
            }
            return Ok(out);
        }
        if let Some(chats) = root
            .get("chats")
            .and_then(|c| c.get("list"))
            .and_then(Value::as_array)
        {
            for chat in chats {
                if let Some(messages) = chat.get("messages").and_then(Value::as_array) {
                    for item in messages {
                        if let Some(obj) = item.as_object()
                            && let Some(msg) = parse_message_object(obj, owner_tg_id)
                        {
                            out.push(msg);
                        }
                    }
                }
            }
            return Ok(out);
        }
        if let Some(arr) = root.as_array() {
            for item in arr {
                if let Some(obj) = item.as_object()
                    && let Some(msg) = parse_message_object(obj, owner_tg_id)
                {
                    out.push(msg);
                }
            }
            return Ok(out);
        }
    }

    let mut out = Vec::new();
    for (idx, line) in trimmed.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(line)
            .map_err(|e| CoreError::Config(format!("ошибка JSONL в строке {}: {e}", idx + 1)))?;
        if let Some(obj) = val.as_object()
            && let Some(msg) = parse_message_object(obj, owner_tg_id)
        {
            out.push(msg);
        }
    }
    Ok(out)
}

/// Нейтрально извлечь факты о собеседнике через LLM без искажения сути и без копирования резкого стиля.
async fn extract_neutral_facts(
    llm: &LlmClient,
    person_id: &str,
    batch: &[ImportedMessage],
) -> CoreResult<LlmExtractedProfile> {
    let transcript = batch
        .iter()
        .map(|m| {
            let who = if m.is_from_owner {
                "Владелица"
            } else {
                "Собеседник"
            };
            format!("{who}: {}", m.text)
        })
        .collect::<Vec<_>>()
        .join("\n");

    let system_prompt = "Ты анализируешь архив личной переписки. Извлеки строго объективные факты о Собеседнике \
(имя, город, интересы/хобби, ключевые события и договорённости) в валидный JSON без markdown-обёртки:\n\
{\"full_name\": null, \"city\": null, \"interests\": [], \"facts\": [], \"notes\": null}\n\
Правила:\n\
1. Не приукрашивай реальность и не додумывай ничего сверх текста.\n\
2. Переформулируй факты нейтральным деловым языком; не копируй грубые, токсичные или резкие выражения.";

    let raw = llm
        .generate_summary_text(person_id, system_prompt, &transcript)
        .await?;
    let cleaned = strip_thoughts_and_roleplay(&raw);
    let json_slice = if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}'))
        && start <= end
    {
        &cleaned[start..=end]
    } else {
        cleaned.trim()
    };

    serde_json::from_str::<LlmExtractedProfile>(json_slice)
        .map_err(|e| CoreError::Config(format!("не удалось разобрать JSON фактов из LLM: {e}")))
}

/// Импортировать файл переписки Telegram в БД с опциональной нейтральной LLM-фильтрацией.
pub async fn import_telegram_history_file(
    pool: &SqlitePool,
    cfg: &AppConfig,
    llm: Option<&LlmClient>,
    memory: Option<&MemoryHub>,
    file_path: &Path,
    mode: InteractionMode,
) -> CoreResult<ImportStats> {
    let raw = fs::read_to_string(file_path)?;
    let owner_tg_id = if cfg.owner.telegram_user_id != 0 {
        cfg.owner.telegram_user_id.to_string()
    } else {
        String::new()
    };

    let messages = parse_telegram_export(&raw, &owner_tg_id)?;
    let interlocutor = messages
        .iter()
        .find(|m| !m.is_from_owner)
        .ok_or_else(|| CoreError::Config("в файле нет сообщений собеседника".into()))?;

    let (user, person, _) = get_or_create_user(
        pool,
        ChannelKind::Telegram,
        &interlocutor.sender_external_id,
        None,
        interlocutor.sender_name.as_deref(),
    )
    .await?;

    set_interaction_mode(pool, &person.id, mode, None).await?;

    let mut stats = ImportStats {
        person_id: person.id.clone(),
        ..Default::default()
    };
    let mut newly_imported = Vec::new();

    for msg in &messages {
        let already_exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM messages WHERE channel = 'telegram' AND user_id = ?1 AND external_msg_id = ?2 LIMIT 1",
        )
        .bind(&user.id)
        .bind(msg.external_msg_id)
        .fetch_optional(pool)
        .await?;

        if already_exists.is_some() {
            stats.skipped_duplicates += 1;
            continue;
        }
        let clean_content = truncate_chars(&msg.text, cfg.server.max_message_chars);
        let role = if msg.is_from_owner {
            "assistant"
        } else {
            "user"
        };
        insert_message(
            pool,
            &NewMessage {
                person_id: &person.id,
                user_id: &user.id,
                session_id: None,
                channel: ChannelKind::Telegram,
                external_msg_id: Some(msg.external_msg_id),
                reply_to_message_id: None,
                role,
                content: clean_content.as_ref(),
                raw_llm_output: None,
                reasoning_trace: None,
                reasoning_mode: None,
                latency_ms: None,
                tokens_out: None,
                owner_override: msg.is_from_owner,
            },
        )
        .await?;
        stats.imported_messages += 1;
        newly_imported.push(msg.clone());
    }
    if let Some(llm_client) = llm
        && !newly_imported.is_empty()
    {
        let mut card: ContactCard =
            get_or_build_contact_card(pool, &person.id, &cfg.persona.timezone).await?;
        if card.full_name.is_none() {
            card.full_name = interlocutor.sender_name.clone();
        }
        for chunk in newly_imported.chunks(25) {
            match extract_neutral_facts(llm_client, &person.id, chunk).await {
                Ok(extracted) => {
                    if card.full_name.is_none() {
                        card.full_name = extracted.full_name;
                    }
                    if card.city.is_none() {
                        card.city = extracted.city;
                    }
                    for interest in extracted.interests {
                        if !interest.trim().is_empty() {
                            card.interests.push(interest);
                        }
                    }
                    if let Some(note) = extracted.notes
                        && !note.trim().is_empty()
                    {
                        card.notes = Some(match card.notes.take() {
                            Some(prev) => format!("{prev}\n{}", note.trim()),
                            None => note.trim().to_string(),
                        });
                    }
                    for fact in extracted.facts {
                        let clean_fact = fact.trim();
                        if clean_fact.is_empty() {
                            continue;
                        }
                        sqlx::query(
                                    "INSERT INTO memory_items (person_id, user_id, channel, memory_type, subject_key,
                                            content, veracity, confidence, status, valid_from, created_at)
                                VALUES (?1, ?2, 'telegram', 'fact', NULL, ?3, ?4, 0.90, 'active', ?5, ?5)",
                                )
                                .bind(&person.id)
                                .bind(&user.id)
                                .bind(clean_fact)
                                .bind(Veracity::Imported.as_str())
                                .bind(now_iso())
                                .execute(pool)
                                .await?;
                        if let Some(hub) = memory {
                            hub.enqueue_retain(RetainTask {
                                person_id: person.id.clone(),
                                user_id: user.id.clone(),
                                channel: "telegram".to_string(),
                                created_at_ts: chunk
                                    .last()
                                    .map(|m| m.timestamp.timestamp())
                                    .unwrap_or_else(|| Utc::now().timestamp()),
                                user_text: clean_fact.to_string(),
                                assistant_text: String::new(),
                            });
                        }
                        stats.extracted_facts += 1;
                    }
                }
                Err(err) => {
                    tracing::warn!("tg_importer: пропущена LLM-экстракция батча: {err}");
                }
            }
        }
        upsert_contact_card(pool, &card).await?;
    }
    Ok(stats)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_telegram_desktop_json_and_jsonl() {
        let json_sample = r#"{
        "name": "Алексей",
        "type": "personal_chat",
        "id": 123456,
        "messages": [
        {"id": 10, "type": "message", "date_unixtime": "1733460000", "from": "Алексей", "from_id": "user123456", "text": "Привет, в субботу бегу полумарафон"},
        {"id": 11, "type": "message", "date_unixtime": "1733460060", "from": "Лера", "from_id": "user999", "text": "Удачного забега!"}
        ]
    }"#;
        let parsed = parse_telegram_export(json_sample, "999").expect("parse json");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].external_msg_id, 10);
        assert!(!parsed[0].is_from_owner);
        assert!(parsed[1].is_from_owner);
        let jsonl_sample = r#"{"id": 20, "type": "message", "date_unixtime": 1733460100, "from_id": "user123456", "text": ["Строка 1 ", {"type": "bold", "text": "важно"}]}"#;
        let parsed_jsonl = parse_telegram_export(jsonl_sample, "999").expect("parse jsonl");
        assert_eq!(parsed_jsonl.len(), 1);
        assert_eq!(parsed_jsonl[0].text, "Строка 1 важно");
    }
}
