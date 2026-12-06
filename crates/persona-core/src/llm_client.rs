// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Клиент генерации к `ai-gateway` (`127.0.0.1:11440`) с гибридным роутингом мышления
//! (`none` / `low` + `reasoning_budget`), скользящим окном `reasoning_trace`,
//! `thought_fallback`, `Output Guard` и `gender_guard`.

use rand::RngExt;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

use crate::{
    config::LlmConfig,
    db::MessageRecord,
    error::{CoreError, CoreResult},
    gender_detector::Gender,
    orchestrator::ActorRole,
    output_guard::{
        has_prompt_or_infra_leak, split_into_bubbles, strip_thoughts_and_roleplay,
        violates_neutral_gender,
    },
    text::truncate_chars,
};

/// Ответы при переполнении контекста: просят сузить вопрос, не называя инфраструктуру.
const OVERFLOW_FALLBACKS: &[&str] = &[
    "Так, дай я переварю — много всего сразу) Напиши коротко, что главное, и я отвечу нормально.",
    "Я на секунду потеряла нить) Напомни одной фразой, о чём мы, — и продолжим.",
    "Приняла) Только давай сначала суть, а подробности потом — а то я запуталась.",
    "Сообщение прямо огромное) Выбери одну мысль, так проще разобраться.",
];

fn is_context_overflow(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "context size exceeded",
        "context full",
        "context length exceeded",
        "maximum context",
        "prompt is too long",
        "prompt tokens",
        "n_ctx",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningMode {
    None,
    Low,
}

impl ReasoningMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeneratedReply {
    pub bubbles: Vec<String>,
    pub typing_delays_ms: Vec<u64>,
    pub raw_llm_output: String,
    pub reasoning_trace: Option<String>,
    pub mode: ReasoningMode,
    pub latency_ms: i64,
    pub tokens_out: Option<i64>,
    /// Ответ дан локальным fallback после переполнения контекста, в память его не пишем.
    pub degraded: bool,
}

pub struct LlmClient {
    http: reqwest::Client,
    cfg: LlmConfig,
}

impl LlmClient {
    pub fn new(cfg: LlmConfig) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.request_timeout_secs.max(5)))
            .build()?;
        Ok(Self { http, cfg })
    }

    /// Выбрать режим генерации (`none` vs `low`) по сложности реплики и контекста.
    pub fn select_mode(
        &self,
        user_text: &str,
        has_open_commitment: bool,
        has_reply_quote: bool,
        memory_rich: bool,
    ) -> ReasoningMode {
        let word_count = user_text.split_whitespace().count();
        if word_count >= self.cfg.thinking_word_threshold
            || has_open_commitment
            || has_reply_quote
            || memory_rich
        {
            ReasoningMode::Low
        } else {
            ReasoningMode::None
        }
    }

    /// Свернуть старые реплики в короткую сводку через тот же шлюз и ту же модель.
    pub async fn summarize_context(
        &self,
        person_id: &str,
        older_messages: &[MessageRecord],
    ) -> CoreResult<String> {
        let transcript = older_messages
            .iter()
            .map(|m| {
                let speaker = if m.role == "assistant" {
                    "Ассистент"
                } else {
                    "Пользователь"
                };
                format!("{speaker}: {}", m.content)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let system_prompt = "Сожми диалог в краткий список фактов и договорённостей. Только факты, без обращения к собеседнику.".to_string();
        let (raw, _trace, _tokens) = self
            .send_completion(
                None,
                person_id,
                &system_prompt,
                &[],
                &transcript,
                ReasoningMode::None,
                false,
                None,
            )
            .await?;
        let summary = strip_thoughts_and_roleplay(&raw);
        if has_prompt_or_infra_leak(&summary, &system_prompt) {
            return Err(CoreError::OutputGuardBlocked(
                "сводка контекста заблокирована выходным фильтром".into(),
            ));
        }
        Ok(summary)
    }

    /// Выполнить одиночный системный запрос (для фильтрации фактов и проактивных напоминаний).
    pub async fn generate_summary_text(
        &self,
        person_id: &str,
        system_prompt: &str,
        user_prompt: &str,
    ) -> CoreResult<String> {
        let (raw, _trace, _tokens) = self
            .send_completion(
                None,
                person_id,
                system_prompt,
                &[],
                user_prompt,
                ReasoningMode::None,
                false,
                None,
            )
            .await?;
        let cleaned = strip_thoughts_and_roleplay(&raw);
        if has_prompt_or_infra_leak(&cleaned, system_prompt) {
            return Err(CoreError::OutputGuardBlocked(
                "ответ заблокирован выходным фильтром".into(),
            ));
        }
        Ok(cleaned)
    }

    /// Выполнить полный цикл генерации с `thought_fallback`, `Output Guard` и `gender_guard`.
    #[allow(clippy::too_many_arguments)]
    pub async fn generate_reply(
        &self,
        role: ActorRole,
        person_id: &str,
        system_prompt: &str,
        history: &[MessageRecord],
        current_user_prompt: &str,
        detected_gender: Gender,
        preferred_mode: ReasoningMode,
        context_summary: Option<&str>,
    ) -> CoreResult<GeneratedReply> {
        let started = Instant::now();
        let mut active_mode = preferred_mode;

        let (mut raw_text, mut trace, mut tokens_out, mut degraded) = self
            .complete_with_budget(
                Some(role),
                person_id,
                system_prompt,
                history,
                current_user_prompt,
                active_mode,
                false,
                context_summary,
            )
            .await?;

        let mut cleaned = strip_thoughts_and_roleplay(&raw_text);

        // 1. thought_fallback: если в Low-Reasoning модель исчерпала бюджет и текст пуст -> повтор в None
        if cleaned.is_empty() && active_mode == ReasoningMode::Low {
            active_mode = ReasoningMode::None;
            let (fb_raw, fb_trace, fb_tok, fb_degraded) = self
                .complete_with_budget(
                    Some(role),
                    person_id,
                    system_prompt,
                    history,
                    current_user_prompt,
                    ReasoningMode::None,
                    false,
                    context_summary,
                )
                .await?;
            raw_text = fb_raw;
            trace = fb_trace;
            tokens_out = fb_tok;
            degraded = fb_degraded;
            cleaned = strip_thoughts_and_roleplay(&raw_text);
        }

        // 2. gender_guard: при Gender::Unknown проверяем отсутствие прямых гендерных окончаний
        if !cleaned.is_empty() && violates_neutral_gender(&cleaned, detected_gender) {
            active_mode = ReasoningMode::None;
            let (gg_raw, gg_trace, gg_tok, gg_degraded) = self
                .complete_with_budget(
                    Some(role),
                    person_id,
                    system_prompt,
                    history,
                    current_user_prompt,
                    ReasoningMode::None,
                    true,
                    context_summary,
                )
                .await?;
            let gg_clean = strip_thoughts_and_roleplay(&gg_raw);
            if !gg_clean.is_empty() && !violates_neutral_gender(&gg_clean, detected_gender) {
                raw_text = gg_raw;
                trace = gg_trace;
                tokens_out = gg_tok;
                cleaned = gg_clean;
                degraded = gg_degraded;
            }
        }

        // 3. Проверка утечки системного промпта и внутренних IP/портов
        if has_prompt_or_infra_leak(&cleaned, system_prompt) {
            return Err(CoreError::OutputGuardBlocked(
                "обнаружена утечка системного промпта или внутренней инфраструктуры".into(),
            ));
        }

        if cleaned.is_empty() {
            cleaned = "Ой, задумалась на секунду) Повтори ещё раз?".to_string();
        }

        let bubbles = split_into_bubbles(&cleaned, &self.cfg);
        let typing_delays_ms = bubbles
            .iter()
            .map(|b| self.compute_typing_delay(b.chars().count()))
            .collect();

        Ok(GeneratedReply {
            bubbles,
            typing_delays_ms,
            raw_llm_output: raw_text,
            reasoning_trace: trace,
            mode: active_mode,
            latency_ms: started.elapsed().as_millis() as i64,
            tokens_out,
            degraded,
        })
    }

    /// Стабильно выбирает одну из человечных реплик, чтобы ответ не выглядел случайным шумом.
    fn degraded_reply_for(seed: &str) -> String {
        let idx = seed
            .bytes()
            .fold(0usize, |acc, b| acc.wrapping_add(b as usize))
            % OVERFLOW_FALLBACKS.len();
        OVERFLOW_FALLBACKS[idx].to_string()
    }

    /// Три ступени деградации: полный контекст -> без истории -> урезанный системный промпт -> человечный ответ.
    #[allow(clippy::too_many_arguments)]
    async fn complete_with_budget(
        &self,
        role: Option<ActorRole>,
        person_id: &str,
        system_prompt: &str,
        history: &[MessageRecord],
        current_user_prompt: &str,
        mode: ReasoningMode,
        reinforce_neutral_gender: bool,
        context_summary: Option<&str>,
    ) -> CoreResult<(String, Option<String>, Option<i64>, bool)> {
        match self
            .send_completion(
                role,
                person_id,
                system_prompt,
                history,
                current_user_prompt,
                mode,
                reinforce_neutral_gender,
                context_summary,
            )
            .await
        {
            Ok((raw, trace, tokens)) => Ok((raw, trace, tokens, false)),
            Err(CoreError::ContextOverflow) => {
                tracing::warn!("контекст переполнен, повтор без истории: person {person_id}");
                let short_prompt = truncate_chars(
                    current_user_prompt,
                    self.cfg.slot_ctx_tokens.saturating_mul(3),
                );
                match self
                    .send_completion(
                        role,
                        person_id,
                        system_prompt,
                        &[],
                        &short_prompt,
                        ReasoningMode::None,
                        reinforce_neutral_gender,
                        None,
                    )
                    .await
                {
                    Ok((raw, trace, tokens)) => Ok((raw, trace, tokens, false)),
                    Err(CoreError::ContextOverflow) => {
                        tracing::warn!(
                            "повтор без истории переполнен, режем системный промпт: person {person_id}"
                        );
                        let short_system = truncate_chars(
                            system_prompt,
                            self.cfg.slot_ctx_tokens.saturating_mul(3),
                        );
                        match self
                            .send_completion(
                                role,
                                person_id,
                                &short_system,
                                &[],
                                &short_prompt,
                                ReasoningMode::None,
                                reinforce_neutral_gender,
                                None,
                            )
                            .await
                        {
                            Ok((raw, trace, tokens)) => Ok((raw, trace, tokens, false)),
                            Err(CoreError::ContextOverflow) => {
                                tracing::warn!(
                                    "слот недоступен, человечный fallback: person {person_id}"
                                );
                                Ok((
                                    Self::degraded_reply_for(current_user_prompt),
                                    None,
                                    None,
                                    true,
                                ))
                            }
                            Err(e) => Err(e),
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_completion(
        &self,
        role: Option<ActorRole>,
        person_id: &str,
        system_prompt: &str,
        history: &[MessageRecord],
        current_user_prompt: &str,
        mode: ReasoningMode,
        reinforce_neutral_gender: bool,
        context_summary: Option<&str>,
    ) -> CoreResult<(String, Option<String>, Option<i64>)> {
        let mut sys = system_prompt.to_string();
        if reinforce_neutral_gender {
            sys.push_str(
                "\n\n[ВАЖНО: Пиши строго без мужских и женских окончаний в адрес собеседника!]",
            );
        }

        let mut messages = Vec::with_capacity(history.len() + 3);
        messages.push(json!({ "role": "system", "content": sys }));
        if let Some(summary) = context_summary {
            messages.push(json!({
                "role": "system",
                "content": format!("[Сводка предыдущего диалога]\n{summary}"),
            }));
        }

        let assistant_indices: Vec<usize> = history
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "assistant")
            .map(|(idx, _)| idx)
            .collect();
        let preserve_from = assistant_indices
            .len()
            .saturating_sub(self.cfg.preserve_thinking_window);
        let preserved_set: std::collections::HashSet<usize> =
            assistant_indices[preserve_from..].iter().copied().collect();

        for (idx, m) in history.iter().enumerate() {
            if m.role == "assistant"
                && mode == ReasoningMode::Low
                && preserved_set.contains(&idx)
                && let Some(ref tr) = m.reasoning_trace
            {
                messages.push(json!({
                    "role": "assistant",
                    "content": m.content,
                    "reasoning_content": tr,
                }));
            } else {
                messages.push(json!({
                    "role": m.role,
                    "content": m.content,
                }));
            }
        }
        messages.push(json!({ "role": "user", "content": current_user_prompt }));

        let (max_tokens, reasoning_effort, template_kwargs, budget) = match mode {
            ReasoningMode::None => (
                self.cfg.fast_max_tokens,
                "none",
                json!({ "enable_thinking": false, "preserve_thinking": false }),
                Value::Null,
            ),
            ReasoningMode::Low => (
                self.cfg.thoughtful_max_tokens,
                "low",
                json!({ "enable_thinking": true, "preserve_thinking": true }),
                json!(self.cfg.thinking_budget_tokens),
            ),
        };

        let mut payload = json!({
            "model": self.cfg.model_name,
            "messages": messages,
            "stream": false,
            "max_tokens": max_tokens,
            "temperature": self.cfg.temperature,
            "top_p": self.cfg.top_p,
            "top_k": self.cfg.top_k,
            "min_p": self.cfg.min_p,
            "dry_multiplier": self.cfg.dry_multiplier,
            "reasoning_effort": reasoning_effort,
            "chat_template_kwargs": template_kwargs,
        });
        if !budget.is_null() {
            payload["reasoning_budget"] = budget;
        }

        let mut req = self
            .http
            .post(self.cfg.chat_url())
            .header(&self.cfg.trust_tier_header, &self.cfg.trust_tier_value)
            .header("X-Session-Id", person_id);
        if let Some(role) = role {
            req = req.header("X-Actor-Role", role.as_header_value());
        }
        let mut req = req.json(&payload);
        if let Some(api_key) = self.cfg.resolve_api_key() {
            req = req.bearer_auth(api_key);
        }
        let resp = req.send().await?;
        if let Err(err) = resp.error_for_status_ref() {
            let body = resp.text().await.unwrap_or_default();
            if is_context_overflow(&body) {
                return Err(CoreError::ContextOverflow);
            }
            return Err(CoreError::Http(err));
        }

        let body: Value = resp.json().await?;
        if body.get("error").is_some() && is_context_overflow(&body.to_string()) {
            return Err(CoreError::ContextOverflow);
        }
        let content = body
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let trace = body
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("reasoning_content"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let tokens_out = body
            .get("usage")
            .and_then(|u| u.get("completion_tokens"))
            .and_then(Value::as_i64);

        Ok((content, trace, tokens_out))
    }

    fn compute_typing_delay(&self, char_count: usize) -> u64 {
        let mut rng = rand::rng();
        let jitter = rng.random_range(
            self.cfg.typing_jitter_min_ms
                ..=self
                    .cfg
                    .typing_jitter_max_ms
                    .max(self.cfg.typing_jitter_min_ms),
        );
        let raw = (char_count as u64)
            .saturating_mul(self.cfg.typing_ms_per_char)
            .saturating_add(jitter);
        raw.clamp(self.cfg.typing_clamp_min_ms, self.cfg.typing_clamp_max_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_context_overflow_from_gateway_error() {
        assert!(is_context_overflow(
            r#"{"error":{"message":"context size exceeded","code":400}}"#
        ));
        assert!(is_context_overflow("Context full: 9000 > 8192"));
        assert!(!is_context_overflow(
            r#"{"error":{"message":"bad api key"}}"#
        ));
    }

    #[test]
    fn fallback_reply_is_human_and_stable() {
        let reply = LlmClient::degraded_reply_for("длинный текст");
        assert_eq!(reply, LlmClient::degraded_reply_for("длинный текст"));
        assert!(reply.chars().count() > 20);
        for marker in [
            "ИИ",
            "контекст",
            "токен",
            "модель",
            "127.0.0.1",
            "11440",
            "ошибка",
        ] {
            assert!(
                !reply
                    .to_ascii_lowercase()
                    .contains(&marker.to_ascii_lowercase())
            );
        }
    }

    #[test]
    fn fallback_reply_passes_output_guard() {
        let reply = LlmClient::degraded_reply_for("спам spam spam");
        assert!(!has_prompt_or_infra_leak(
            &reply,
            "системный промпт персонажа"
        ));
    }
}
