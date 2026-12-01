// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Единый оркестратор диалога (`ChatOrchestrator`), используемый и веб-интерфейсом
//! (`persona-web`), и адаптером Telegram (`persona-tg`).

use std::{path::PathBuf, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use sqlx::sqlite::SqlitePool;

use crate::{
    config::AppConfig,
    db::{
        ChannelKind, NewMessage, fetch_message_by_id, fetch_recent_messages, get_or_create_user,
        insert_message, update_person_gender,
    },
    error::{CoreError, CoreResult},
    gender_detector::accumulate_gender,
    identity_linker::{LinkOutcome, extract_and_store_tg_handle, resolve_telegram_identity},
    llm_client::LlmClient,
    memory_clients::{MemoryHub, RetainTask},
    time_context::current_time_prompt_value,
};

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
                &turn.text,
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

        // 2. Извлечение упомянутого @username и обновление детектора пола
        let _ =
            extract_and_store_tg_handle(&self.pool, &person.id, &user.id, turn.channel, &turn.text)
                .await;

        let (new_gender, new_conf) =
            accumulate_gender(person.detected_gender, person.gender_confidence, &turn.text);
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
                content: &turn.text,
                raw_llm_output: None,
                reasoning_trace: None,
                reasoning_mode: None,
                latency_ms: None,
                tokens_out: None,
            },
        )
        .await?;

        // 4. Форматирование цитаты Reply (если пользователь ответил на конкретное сообщение)
        let mut formatted_user_prompt = turn.text.clone();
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
            let snippet: String = quoted.content.chars().take(140).collect();
            formatted_user_prompt = format!(
                "[Ответ на сообщение ({author}): «{snippet}»]\n{}",
                turn.text
            );
        }

        // 5. Polyphonic Recall + сборка системного промпта (оптимизирована под KV-кэш)
        let (mut memory_context, has_open_commitment, memory_rich) = self
            .memory
            .polyphonic_recall(&self.pool, &person.id, &turn.text)
            .await;
        if let Some(hint) = soft_link_hint {
            memory_context.push('\n');
            memory_context.push_str(&hint);
        }

        let current_time = current_time_prompt_value(&self.cfg.persona)?;
        let template = self.load_system_prompt_template()?;
        let system_prompt = template
            .replace(
                "{{gender_instruction}}",
                person.detected_gender.prompt_instruction(),
            )
            .replace("{{current_time}}", &current_time)
            .replace("{{memory_context}}", &memory_context);

        let mut history = fetch_recent_messages(&self.pool, &person.id, 30).await?;
        if history.last().is_some_and(|m| m.id == user_msg_id) {
            history.pop();
        }

        // 6. Генерация ответа через ai-gateway (:11440)
        let mode = self.llm.select_mode(
            &turn.text,
            has_open_commitment,
            has_reply_quote,
            memory_rich,
        );
        let generated = self
            .llm
            .generate_reply(
                &person.id,
                &system_prompt,
                &history,
                &formatted_user_prompt,
                person.detected_gender,
                mode,
            )
            .await?;

        // 7. Запись каждого бабла ответа в SQLite WAL
        let mut out_bubbles = Vec::with_capacity(generated.bubbles.len());
        for (idx, bubble_text) in generated.bubbles.iter().enumerate() {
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
        let full_reply = generated.bubbles.join(" ");
        if turn.passed_input_guard
            && user.trust_score >= self.cfg.security.pow_elevated_trust_threshold
            && !full_reply.trim().is_empty()
            && !Self::contains_sensitive_secret(&turn.text)
            && !Self::contains_sensitive_secret(&full_reply)
        {
            self.memory.enqueue_retain(RetainTask {
                person_id: person.id.clone(),
                user_id: user.id.clone(),
                channel: turn.channel.as_str().to_string(),
                created_at_ts: turn.timestamp.timestamp(),
                user_text: turn.text,
                assistant_text: full_reply,
            });
        }

        Ok(TurnResponse {
            person_id: person.id,
            user_id: user.id,
            user_message_id: user_msg_id,
            bubbles: out_bubbles,
        })
    }
}
