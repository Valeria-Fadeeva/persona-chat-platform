// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Единый оркестратор диалога (`ChatOrchestrator`), используемый и веб-интерфейсом
//! (`persona-web`), и адаптером Telegram (`persona-tg`).

use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::Duration,
};

use chrono::{DateTime, Utc};
use sqlx::sqlite::SqlitePool;

use crate::{
    config::{AppConfig, OwnerConfig},
    db::{
        ChannelKind, MessageRecord, NewMessage, fetch_message_by_id, fetch_recent_messages,
        get_or_create_user, insert_message, update_person_gender,
    },
    error::{CoreError, CoreResult},
    gender_detector::accumulate_gender,
    identity_linker::{LinkOutcome, extract_and_store_tg_handle, resolve_telegram_identity},
    llm_client::LlmClient,
    memory_clients::{MemoryHub, RetainTask},
    telegram_state,
    text::truncate_chars,
    time_context::current_time_prompt_value,
};

use regex::Regex;

/// Маркер осознанного молчания: если модель вернула его, ответ не отправляется.
pub const NO_REPLY_TOKEN: &str = "[[NO_REPLY]]";

/// Инструкция добавляется только для собеседников, чтобы не менять промпт владельца.
const NO_REPLY_INSTRUCTION: &str = "\n\n[Если отвечать не нужно, выведи ровно [[NO_REPLY]] и ничего больше. Это осознанное молчание, не отказ.]";

/// Мягкие личные границы собеседника без агрессии.
const SOFT_HOLD_INSTRUCTION: &str = "\n\n[Режим мягких границ: отвечай кратко и без навязчивости; если тема закрыта, используй [[NO_REPLY]].]";

/// Порог доверия для записи реплик в долговременную память (AGENTS.md).
const MEMORY_TRUST_THRESHOLD: i32 = 70;

/// Роль отправителя в текущем ходе диалога.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorRole {
    Owner,
    Interlocutor,
}

impl ActorRole {
    /// Значение заголовка `X-Actor-Role` для `ai-gateway`.
    pub fn as_header_value(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Interlocutor => "interlocutor",
        }
    }

    /// Владелец определяется каноническим `person_id` или Telegram `user_id`.
    pub fn for_identity(
        owner: &OwnerConfig,
        person_id: &str,
        telegram_user_id: Option<&str>,
    ) -> Self {
        let by_person =
            !owner.canonical_person_id.is_empty() && owner.canonical_person_id == person_id;
        let by_telegram = owner.telegram_user_id != 0
            && telegram_user_id
                .and_then(|id| id.trim().parse::<i64>().ok())
                .is_some_and(|id| id == owner.telegram_user_id);
        if by_person || by_telegram {
            Self::Owner
        } else {
            Self::Interlocutor
        }
    }
}

/// Осознанное молчание: ровно маркер или маркер в начале ответа.
pub fn is_no_reply(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed == NO_REPLY_TOKEN || trimmed.starts_with(NO_REPLY_TOKEN)
}
const RECENT_MESSAGES_LIMIT: usize = 6;

/// Потолок одной реплики истории и reasoning-следа в промпте (защита от копипасты и спама).
const MAX_HISTORY_MESSAGE_CHARS: usize = 2_000;
/// Сводка не должна сама съедать слот.
const MAX_SUMMARY_CHARS: usize = 1_200;
/// Память не должна раздувать системный промпт.
const MAX_MEMORY_CONTEXT_CHARS: usize = 2_000;

static DATA_URL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)data:([a-z0-9.+-]+/[a-z0-9.+-]+)?;base64,[A-Za-z0-9+/=\r\n]+").ok()
});

fn data_url_re() -> Option<&'static Regex> {
    DATA_URL_RE.as_ref()
}

/// Заменить `data:<mime>;base64,...` на короткий текстовый якорь до записи в БД и промпт.
fn anchor_media(text: &str) -> Cow<'_, str> {
    let Some(re) = data_url_re() else {
        return Cow::Borrowed(text);
    };
    if !re.is_match(text) {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in re.find_iter(text) {
        out.push_str(&text[last..found.start()]);
        let mime = re
            .captures(found.as_str())
            .and_then(|c| c.get(1))
            .map_or("", |m| m.as_str())
            .to_ascii_lowercase();
        let label = if mime.starts_with("image/") {
            "Фото"
        } else if mime.starts_with("audio/") {
            "Голосовое"
        } else if mime.starts_with("video/") {
            "Видео"
        } else {
            "Файл"
        };
        out.push('[');
        out.push_str(label);
        if !mime.is_empty() {
            out.push_str(": ");
            out.push_str(&mime);
        }
        out.push(']');
        last = found.end();
    }
    out.push_str(&text[last..]);
    Cow::Owned(out)
}

/// Консервативная эвристика без внешнего токенайзера: ~3 символа на токен.
fn estimate_tokens(text: &str) -> usize {
    text.chars().count() / 3 + 1
}

fn estimate_history_tokens(history: &[MessageRecord]) -> usize {
    history
        .iter()
        .map(|m| estimate_tokens(&m.content) + 4) // role/разделители
        .sum()
}

/// Вернуть индекс, до которого историю нужно свернуть, если бюджет превышен.
fn should_compact(
    estimated_tokens: usize,
    budget_tokens: usize,
    history_len: usize,
    keep_last: usize,
) -> Option<usize> {
    if estimated_tokens > budget_tokens && history_len > keep_last {
        Some(history_len - keep_last)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct IncomingTurn {
    pub channel: ChannelKind,
    pub external_user_id: String,
    pub tg_username: Option<String>,
    pub display_name: Option<String>,
    pub external_msg_id: Option<i64>,
    pub reply_to_message_id: Option<i64>,
    pub session_id: Option<String>,
    pub text: String,
    pub timestamp: DateTime<Utc>,
    pub passed_input_guard: bool,
}

#[derive(Debug, Clone)]
pub struct OutgoingBubble {
    pub message_id: i64,
    pub text: String,
    pub reply_to_message_id: Option<i64>,
    pub typing_duration: Duration,
}

#[derive(Debug, Clone)]
pub struct TurnResponse {
    pub person_id: String,
    pub user_id: String,
    pub user_message_id: i64,
    pub bubbles: Vec<OutgoingBubble>,
    pub should_send: bool,
}

#[derive(Clone)]
pub struct ChatOrchestrator {
    pub cfg: Arc<AppConfig>,
    pub pool: SqlitePool,
    pub llm: Arc<LlmClient>,
    pub memory: MemoryHub,
    prompt_path: PathBuf,
}

impl ChatOrchestrator {
    pub fn new(cfg: AppConfig, pool: SqlitePool) -> CoreResult<Self> {
        let llm = Arc::new(LlmClient::new(cfg.llm.clone())?);
        let memory = MemoryHub::spawn(&cfg.memory)?;
        let prompt_path =
            PathBuf::from(&cfg.server.prompts_dir).join(&cfg.server.system_prompt_file);
        Ok(Self {
            cfg: Arc::new(cfg),
            pool,
            llm,
            memory,
            prompt_path,
        })
    }

    pub fn load_system_prompt_template(&self) -> CoreResult<String> {
        Ok(std::fs::read_to_string(&self.prompt_path)?)
    }

    pub fn contains_sensitive_secret(text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        if lower.contains("-----begin ") && lower.contains("private key-----") {
            return true;
        }
        for prefix in ["sk-", "ghp_", "github_pat_", "mlw-", "eyjhbgci"] {
            if lower.contains(prefix) {
                return true;
            }
        }
        // Проверка формата токена Telegram Bot API: <8-10 цифр>:<35 символов>
        for token in text.split_whitespace() {
            let clean = token.trim_matches(|c: char| {
                !c.is_ascii_alphanumeric() && c != ':' && c != '_' && c != '-'
            });
            if let Some((id_part, secret_part)) = clean.split_once(':')
                && (8..=10).contains(&id_part.len())
                && id_part.chars().all(|c| c.is_ascii_digit())
                && secret_part.len() >= 30
                && secret_part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return true;
            }
        }
        false
    }

    /// Обработать один ход диалога (из Web или Telegram) от получения реплики до записи ответа.
    pub async fn process_turn(&self, turn: IncomingTurn) -> CoreResult<TurnResponse> {
        let (mut user, mut person, _is_new) = get_or_create_user(
            &self.pool,
            turn.channel,
            &turn.external_user_id,
            turn.tg_username.as_deref(),
            turn.display_name.as_deref(),
        )
        .await?;

        // Сначала сворачиваем медиа, затем режем слишком длинный ввод по лимиту конфигурации.
        let media_anchored = anchor_media(&turn.text);
        let anchored_text = truncate_chars(&media_anchored, self.cfg.server.max_message_chars);

        if user.is_banned || user.trust_score < self.cfg.security.ban_trust_threshold {
            return Err(CoreError::UserBanned(
                user.ban_reason.unwrap_or_else(|| "доступ ограничен".into()),
            ));
        }

        // 1. Сквозная идентификация при входе из Telegram
        let mut soft_link_hint: Option<String> = None;
        if turn.channel == ChannelKind::Telegram {
            match resolve_telegram_identity(
                &self.pool,
                &user.id,
                &person.id,
                turn.tg_username.as_deref(),
                anchored_text.as_ref(),
                &self.cfg.identity_linker,
            )
            .await?
            {
                LinkOutcome::Confirmed {
                    canonical_person_id,
                    ..
                } => {
                    user.person_id = canonical_person_id.clone();
                    person = crate::db::get_person(&self.pool, &canonical_person_id).await?;
                }
                LinkOutcome::SoftCandidate { .. } => {
                    soft_link_hint = Some(
                        "Примечание: собеседник очень похож на человека, с которым вы недавно общались на сайте — можно ненавязчиво уточнить в разговоре, с сайта ли он."
                            .to_string(),
                    );
                }
                LinkOutcome::AlreadyLinked { .. } | LinkOutcome::NotMatched => {}
            }
        }

        // Роль определяется после сквозного связывания: владелец может быть слит в канонический профиль.
        let role = ActorRole::for_identity(
            &self.cfg.owner,
            &person.id,
            if turn.channel == ChannelKind::Telegram {
                Some(user.external_id.as_str())
            } else {
                None
            },
        );

        // 2. Извлечение упомянутого @username и обновление детектора пола
        let _ = extract_and_store_tg_handle(
            &self.pool,
            &person.id,
            &user.id,
            turn.channel,
            anchored_text.as_ref(),
        )
        .await;

        let (new_gender, new_conf) = accumulate_gender(
            person.detected_gender,
            person.gender_confidence,
            anchored_text.as_ref(),
        );
        if new_gender != person.detected_gender
            || (new_conf - person.gender_confidence).abs() > 0.01
        {
            person.detected_gender = new_gender;
            person.gender_confidence = new_conf;
            update_person_gender(&self.pool, &person.id, new_gender, new_conf).await?;
        }

        // 3. Сохраняем сообщение пользователя в SQLite WAL
        let user_msg_id = insert_message(
            &self.pool,
            &NewMessage {
                person_id: &person.id,
                user_id: &user.id,
                session_id: turn.session_id.as_deref(),
                channel: turn.channel,
                external_msg_id: turn.external_msg_id,
                reply_to_message_id: turn.reply_to_message_id,
                role: "user",
                content: anchored_text.as_ref(),
                raw_llm_output: None,
                reasoning_trace: None,
                reasoning_mode: None,
                latency_ms: None,
                tokens_out: None,
                owner_override: false,
            },
        )
        .await?;

        // 4. Форматирование цитаты Reply (если пользователь ответил на конкретное сообщение)
        let mut formatted_user_prompt = anchored_text.to_string();
        let mut has_reply_quote = false;
        if let Some(reply_id) = turn.reply_to_message_id
            && let Some(quoted) = fetch_message_by_id(&self.pool, &person.id, reply_id).await?
        {
            has_reply_quote = true;
            let author = if quoted.role == "assistant" {
                self.cfg.persona.name.as_str()
            } else {
                "Пользователь"
            };
            let snippet: String = anchor_media(&quoted.content).chars().take(140).collect();
            formatted_user_prompt = format!(
                "[Ответ на сообщение ({author}): «{snippet}»]\n{}",
                anchored_text.as_ref()
            );
        }

        let prompt_char_cap = self.cfg.llm.slot_ctx_tokens.saturating_mul(3) / 2;
        let user_prompt = truncate_chars(&formatted_user_prompt, prompt_char_cap).into_owned();

        // 5. Polyphonic Recall + сборка системного промпта (оптимизирована под KV-кэш)
        let (mut memory_context, has_open_commitment, memory_rich) = self
            .memory
            .polyphonic_recall(&self.pool, &person.id, anchored_text.as_ref())
            .await;
        if let Some(hint) = soft_link_hint {
            memory_context.push('\n');
            memory_context.push_str(&hint);
        }

        let memory_context = truncate_chars(&memory_context, MAX_MEMORY_CONTEXT_CHARS);

        let current_time = current_time_prompt_value(&self.cfg.persona)?;
        let template = self.load_system_prompt_template()?;
        let mut system_prompt = template
            .replace(
                "{{gender_instruction}}",
                person.detected_gender.prompt_instruction(),
            )
            .replace("{{current_time}}", &current_time)
            .replace("{{memory_context}}", &memory_context);
        let interaction_mode = telegram_state::get_interaction_mode(&self.pool, &person.id)
            .await
            .unwrap_or(telegram_state::InteractionMode::Active);
        if role == ActorRole::Interlocutor {
            system_prompt.push_str(NO_REPLY_INSTRUCTION);
            if interaction_mode == telegram_state::InteractionMode::SoftHold {
                system_prompt.push_str(SOFT_HOLD_INSTRUCTION);
            }
        }

        let mut history: Vec<MessageRecord> = fetch_recent_messages(&self.pool, &person.id, 30)
            .await?
            .into_iter()
            .map(|mut m| {
                if let Cow::Owned(anchored) = anchor_media(&m.content) {
                    m.content = anchored;
                }
                if m.content.chars().count() > MAX_HISTORY_MESSAGE_CHARS {
                    m.content = truncate_chars(&m.content, MAX_HISTORY_MESSAGE_CHARS).into_owned();
                }
                if let Some(trace) = m.reasoning_trace.as_mut()
                    && trace.chars().count() > MAX_HISTORY_MESSAGE_CHARS
                {
                    *trace = truncate_chars(trace, MAX_HISTORY_MESSAGE_CHARS).into_owned();
                }
                m
            })
            .collect();
        if history.last().is_some_and(|m| m.id == user_msg_id) {
            history.pop();
        }

        // 6. Оценка бюджета и компакция: последние реплики дословно, старые — в сводку.
        let mode = self.llm.select_mode(
            anchored_text.as_ref(),
            has_open_commitment,
            has_reply_quote,
            memory_rich,
        );
        let budget = (self.cfg.llm.slot_ctx_tokens as f64
            * f64::from(self.cfg.llm.compaction_threshold_ratio)) as usize;
        let estimated = estimate_tokens(&system_prompt)
            + estimate_tokens(&user_prompt)
            + estimate_history_tokens(&history)
            + 4;
        let mut effective_history = history;
        let mut context_summary: Option<String> = None;
        if let Some(split_at) = should_compact(
            estimated,
            budget,
            effective_history.len(),
            RECENT_MESSAGES_LIMIT,
        ) {
            let older = effective_history[..split_at].to_vec();
            let recent = effective_history.split_off(split_at);
            match self.llm.summarize_context(&person.id, &older).await {
                Ok(summary) if !summary.trim().is_empty() => {
                    context_summary =
                        Some(truncate_chars(&summary, MAX_SUMMARY_CHARS).into_owned());
                }
                Ok(_) => tracing::warn!("пустая сводка контекста: person {}", person.id),
                Err(e) => tracing::warn!("компакция пропущена: {e}"),
            }
            effective_history = recent;
        }

        let generated = self
            .llm
            .generate_reply(
                role,
                &person.id,
                &system_prompt,
                &effective_history,
                &user_prompt,
                person.detected_gender,
                mode,
                context_summary.as_deref(),
            )
            .await?;

        // Осознанное молчание доступно только собеседнику; владелец всегда получает ответ.
        let should_send = role == ActorRole::Owner
            || !generated
                .bubbles
                .first()
                .is_some_and(|text| is_no_reply(text));
        let reply_bubbles: &[String] = if should_send { &generated.bubbles } else { &[] };
        // 7. Запись каждого бабла ответа в SQLite WAL
        let mut out_bubbles = Vec::with_capacity(reply_bubbles.len());
        for (idx, bubble_text) in reply_bubbles.iter().enumerate() {
            let delay_ms = generated.typing_delays_ms.get(idx).copied().unwrap_or(1200);
            let msg_id = insert_message(
                &self.pool,
                &NewMessage {
                    person_id: &person.id,
                    user_id: &user.id,
                    session_id: turn.session_id.as_deref(),
                    channel: turn.channel,
                    external_msg_id: None,
                    reply_to_message_id: None,
                    role: "assistant",
                    content: bubble_text,
                    raw_llm_output: if idx == 0 {
                        Some(&generated.raw_llm_output)
                    } else {
                        None
                    },
                    reasoning_trace: if idx == 0 {
                        generated.reasoning_trace.as_deref()
                    } else {
                        None
                    },
                    reasoning_mode: Some(generated.mode.as_str()),
                    latency_ms: Some(generated.latency_ms),
                    tokens_out: generated.tokens_out,
                    owner_override: false,
                },
            )
            .await?;

            out_bubbles.push(OutgoingBubble {
                message_id: msg_id,
                text: bubble_text.clone(),
                reply_to_message_id: None,
                typing_duration: Duration::from_millis(delay_ms),
            });
        }

        // 8. Memory Write Guard: в Hindsight и Qdrant пишем только проверенные реплики без секретов
        let full_reply = reply_bubbles.join(" ");
        if turn.passed_input_guard
            && user.trust_score >= self.cfg.security.pow_elevated_trust_threshold
            && !full_reply.trim().is_empty()
            && !generated.degraded
            && !Self::contains_sensitive_secret(anchored_text.as_ref())
            && !Self::contains_sensitive_secret(&full_reply)
        {
            self.memory.enqueue_retain(RetainTask {
                person_id: person.id.clone(),
                user_id: user.id.clone(),
                channel: turn.channel.as_str().to_string(),
                created_at_ts: turn.timestamp.timestamp(),
                user_text: anchored_text.into_owned(),
                assistant_text: full_reply,
            });
        }

        Ok(TurnResponse {
            person_id: person.id,
            user_id: user.id,
            user_message_id: user_msg_id,
            bubbles: out_bubbles,
            should_send,
        })
    }

    /// Записать реплику владельца из Userbot в ленту собеседника (`target_chat_id`):
    /// без ответа модели, но с пометкой `owner_override = true` и постановкой `ManualPause`
    /// именно на собеседника. Возвращает `Some(interlocutor_person_id)` при успешной записи.
    pub async fn record_owner_override(
        &self,
        owner_external_id: &str,
        target_chat_id: i64,
        text: &str,
        timestamp: DateTime<Utc>,
    ) -> CoreResult<Option<String>> {
        // 1. Убеждаемся, что отправитель — действительно владелец
        let owner_role = ActorRole::for_identity(
            &self.cfg.owner,
            &self.cfg.owner.canonical_person_id,
            Some(owner_external_id),
        );
        if owner_role != ActorRole::Owner {
            return Ok(None);
        }

        // 2. Определяем собеседника: сначала по существующей привязке `telegram_chats`,
        //    а если диалог первый — по `target_chat_id` (в личке Telegram chat_id == user_id собеседника).
        let (peer_user, peer_person) = if let Some(chat) =
            telegram_state::get_telegram_chat(&self.pool, target_chat_id).await?
        {
            let person = crate::db::get_person(&self.pool, &chat.person_id).await?;
            let (user, _, _) = get_or_create_user(
                &self.pool,
                ChannelKind::Telegram,
                &target_chat_id.to_string(),
                chat.username.as_deref(),
                person.canonical_name.as_deref(),
            )
            .await?;
            (user, person)
        } else {
            let (user, person, _) = get_or_create_user(
                &self.pool,
                ChannelKind::Telegram,
                &target_chat_id.to_string(),
                None,
                None,
            )
            .await?;
            (user, person)
        };

        // Не ставим паузу и не пишем override в избранное/чат с самим собой
        if ActorRole::for_identity(
            &self.cfg.owner,
            &peer_person.id,
            Some(&peer_user.external_id),
        ) == ActorRole::Owner
        {
            return Ok(None);
        }

        if peer_user.trust_score < MEMORY_TRUST_THRESHOLD {
            return Ok(None);
        }

        // 3. Сохраняем ручную реплику владелицы в историю собеседника как `assistant` (`owner_override = true`)
        insert_message(
            &self.pool,
            &NewMessage {
                person_id: &peer_person.id,
                user_id: &peer_user.id,
                session_id: None,
                channel: ChannelKind::Telegram,
                external_msg_id: None,
                reply_to_message_id: None,
                role: "assistant",
                content: text,
                raw_llm_output: None,
                reasoning_trace: None,
                reasoning_mode: None,
                latency_ms: None,
                tokens_out: None,
                owner_override: true,
            },
        )
        .await?;

        // 4. Вешаем ручную паузу на `manual_pause_secs` именно на этого собеседника
        let pause_until = timestamp.timestamp() + self.cfg.telegram.manual_pause_secs as i64;
        telegram_state::set_interaction_mode(
            &self.pool,
            &peer_person.id,
            telegram_state::InteractionMode::ManualPause,
            Some(pause_until),
        )
        .await?;

        // 5. Отправляем реплику владелицы в память этого собеседника
        self.memory.enqueue_retain(RetainTask {
            person_id: peer_person.id.clone(),
            user_id: peer_user.id,
            channel: ChannelKind::Telegram.as_str().to_string(),
            created_at_ts: timestamp.timestamp(),
            user_text: String::new(),
            assistant_text: text.to_string(),
        });

        Ok(Some(peer_person.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_media_replaces_data_urls() {
        let text =
            "Смотри data:image/png;base64,iVBORw0KGgoAAA== и data:audio/ogg;base64,T2dnSw== готово";
        let anchored = anchor_media(text);
        assert!(anchored.contains("[Фото: image/png]"));
        assert!(anchored.contains("[Голосовое: audio/ogg]"));
        assert!(!anchored.contains("base64"));
        assert!(matches!(anchor_media("обычный текст"), Cow::Borrowed(_)));
    }

    #[test]
    fn estimate_tokens_scales_with_text() {
        assert_eq!(estimate_tokens(""), 1);
        assert_eq!(estimate_tokens(&"а".repeat(30)), 11);
        assert!(estimate_tokens(&"а".repeat(90)) > estimate_tokens(&"а".repeat(30)));
    }

    #[test]
    fn should_compact_respects_threshold_and_keep_last_six() {
        assert_eq!(should_compact(100, 100, 10, 6), None);
        assert_eq!(should_compact(101, 100, 10, 6), Some(4));
        assert_eq!(should_compact(200, 100, 4, 6), None);
        assert_eq!(should_compact(200, 100, 8, 6), Some(2));
    }

    #[test]
    fn owner_role_matches_canonical_id_or_telegram_id() {
        let owner = OwnerConfig {
            canonical_person_id: "canonical".into(),
            telegram_user_id: 42,
        };
        assert_eq!(
            ActorRole::for_identity(&owner, "canonical", Some("999")),
            ActorRole::Owner
        );
        assert_eq!(
            ActorRole::for_identity(&owner, "other", Some("42")),
            ActorRole::Owner
        );
        assert_eq!(
            ActorRole::for_identity(&owner, "other", Some("43")),
            ActorRole::Interlocutor
        );
        assert_eq!(
            ActorRole::for_identity(&owner, "other", None),
            ActorRole::Interlocutor
        );
        assert_eq!(
            ActorRole::for_identity(&OwnerConfig::default(), "canonical", Some("42")),
            ActorRole::Interlocutor
        );
    }

    #[test]
    fn no_reply_accepts_only_token_or_prefix() {
        assert!(is_no_reply("[[NO_REPLY]]"));
        assert!(is_no_reply("  [[NO_REPLY]]\n"));
        assert!(is_no_reply("[[NO_REPLY]] потом подумаю"));
        assert!(!is_no_reply("думаю… [[NO_REPLY]]"));
        assert!(!is_no_reply(""));
    }
}
