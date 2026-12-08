// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Бинарник `persona-tg-bot`: двухконтурный адаптер Telegram (Bot API + MTProto Userbot)
//! поверх единого `ChatOrchestrator` из `persona-core`.

mod bot_api;
mod connector;
mod debouncer;
mod humanizer;
mod mtproto;
mod scheduler;
mod ws_bridge;

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use chrono::{DateTime, Utc};
use clap::Parser;
use persona_core::{
    config::AppConfig,
    db::{ChannelKind, NewMessage, init_sqlite_pool},
    orchestrator::{ActorRole, ChatOrchestrator, IncomingTurn, OutgoingBubble},
    telegram_state,
};
use persona_security::input_guard::{GuardVerdict, inspect_user_input};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::{
    debouncer::{MergedTgBatch, PendingTgMessage, TgDebouncer},
    humanizer::{is_sleep_time, read_reaction_delay},
};

/// Отложенные сообщения, ждущие окончания ручной паузы. Ключ — `chat_id`.
pub type PendingPayloads = Arc<Mutex<HashMap<i64, PendingTgMessage>>>;

/// Общий лок, чтобы проактивный планировщик не сработал одновременно в двух контурах.
pub type ProactiveLock = Arc<Mutex<()>>;

#[derive(Parser, Debug)]
#[command(
    name = "persona-tg-bot",
    about = "Telegram Bot API + Userbot адаптер для persona-chat-platform"
)]
struct Cli {
    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,
}

/// Прогнать пачку через оркестратор. Возвращает канонический `person_id` и баблы.
///
/// При `[[NO_REPLY]]` список баблов пуст, а ответ ассистента в БД не пишется.
pub async fn generate_telegram_reply(
    orchestrator: &ChatOrchestrator,
    batch: MergedTgBatch,
) -> anyhow::Result<(String, Vec<OutgoingBubble>)> {
    let tz = orchestrator.cfg.persona.parsed_timezone()?;

    if is_sleep_time(
        Utc::now(),
        tz,
        orchestrator.cfg.telegram.sleep_start_hour,
        orchestrator.cfg.telegram.sleep_end_hour,
    ) {
        info!(
            "persona-tg: ночное окно сна ({}..{}), ответ отложен",
            orchestrator.cfg.telegram.sleep_start_hour, orchestrator.cfg.telegram.sleep_end_hour
        );
        return Ok((String::new(), Vec::new()));
    }
    let blocked = match telegram_state::get_telegram_chat(&orchestrator.pool, batch.chat_id).await?
    {
        Some(chat) => telegram_state::get_interaction_mode(&orchestrator.pool, &chat.person_id)
            .await
            .is_ok_and(|mode| mode == telegram_state::InteractionMode::Blocked),
        None => false,
    };
    if blocked {
        info!(
            "persona-tg: чат {} в режиме blocked, ответ не отправляется",
            batch.chat_id
        );
        return Ok((String::new(), Vec::new()));
    }

    let clean_text = match inspect_user_input(
        &batch.combined_text,
        orchestrator.cfg.server.max_message_chars,
    ) {
        GuardVerdict::Allow { sanitized_text } => sanitized_text,
        GuardVerdict::Reject { reason, .. } => {
            warn!(
                "persona-tg: сообщение от {} отклонено InputGuard ({reason})",
                batch.tg_user_id
            );
            return Ok((String::new(), Vec::new()));
        }
    };

    tokio::time::sleep(read_reaction_delay()).await;

    let turn = IncomingTurn {
        channel: ChannelKind::Telegram,
        external_user_id: batch.tg_user_id.clone(),
        tg_username: batch.tg_username.clone(),
        display_name: batch.display_name.clone(),
        external_msg_id: Some(batch.last_external_msg_id),
        reply_to_message_id: batch.reply_to_external_id,
        session_id: None,
        text: clean_text,
        timestamp: batch.timestamp,
        passed_input_guard: true,
    };

    let resp = orchestrator.process_turn(turn).await?;
    if !resp.should_send {
        info!(
            "persona-tg: осознанное молчание для {} ([[NO_REPLY]])",
            batch.tg_user_id
        );
        return Ok((resp.person_id, Vec::new()));
    }
    Ok((resp.person_id, resp.bubbles))
}

/// Совместимая обёртка для вызовов, которым нужны только тексты ответа.
pub async fn process_telegram_batch(
    orchestrator: &ChatOrchestrator,
    batch: MergedTgBatch,
) -> anyhow::Result<Vec<String>> {
    let (_person_id, bubbles) = generate_telegram_reply(orchestrator, batch).await?;
    Ok(bubbles.into_iter().map(|bubble| bubble.text).collect())
}

/// Отправить сгенерированные баблы и зафиксировать состояние чата/паузу.
pub async fn deliver_reply<F, Fut>(
    orchestrator: &ChatOrchestrator,
    batch: &MergedTgBatch,
    person_id: &str,
    bubbles: Vec<OutgoingBubble>,
    mut send: F,
) -> anyhow::Result<()>
where
    F: FnMut(OutgoingBubble) -> Fut,
    Fut: Future<Output = anyhow::Result<Option<i64>>>,
{
    let mut last_bot_msg_id = None;
    let mut sent_any = false;
    for bubble in bubbles {
        if let Some(msg_id) = send(bubble).await? {
            last_bot_msg_id = Some(msg_id);
            sent_any = true;
        }
    }
    let role = ActorRole::for_identity(&orchestrator.cfg.owner, person_id, Some(&batch.tg_user_id));
    note_sent_reply(
        orchestrator,
        batch,
        person_id,
        role,
        last_bot_msg_id,
        sent_any,
    )
    .await
}

/// Сохранить привязку чата, кэш `msg_id` и при необходимости сбросить истёкшую ручную паузу.
pub async fn note_sent_reply(
    orchestrator: &ChatOrchestrator,
    batch: &MergedTgBatch,
    person_id: &str,
    _role: ActorRole,
    last_bot_msg_id: Option<i64>,
    sent_any: bool,
) -> anyhow::Result<()> {
    if person_id.trim().is_empty() {
        return Ok(());
    }
    telegram_state::upsert_telegram_chat(
        &orchestrator.pool,
        batch.chat_id,
        person_id,
        batch.channel_type.as_str(),
        batch.tg_username.as_deref(),
    )
    .await?;

    if let Some(msg_id) = last_bot_msg_id {
        telegram_state::set_bot_message_id(&orchestrator.pool, batch.chat_id, msg_id).await?;
    }

    // Если собеседник был в режиме `ManualPause`, после истечения паузы и ответа бота
    // возвращаем режим в `Active` (при этом `SoftHold` и `Blocked` не трогаем).
    if sent_any
        && let Ok(telegram_state::InteractionMode::ManualPause) =
            telegram_state::get_interaction_mode(&orchestrator.pool, person_id).await
    {
        telegram_state::set_interaction_mode(
            &orchestrator.pool,
            person_id,
            telegram_state::InteractionMode::Active,
            None,
        )
        .await?;
    }
    Ok(())
}

/// Проверить ручную паузу для чата.
pub async fn chat_is_paused(orchestrator: &ChatOrchestrator, chat_id: i64) -> anyhow::Result<bool> {
    let Some(record) = telegram_state::get_telegram_chat(&orchestrator.pool, chat_id).await? else {
        return Ok(false);
    };
    telegram_state::is_manually_paused(
        &orchestrator.pool,
        &record.person_id,
        Utc::now().timestamp(),
    )
    .await
    .map_err(Into::into)
}

/// Отложить сообщение до окончания ручной паузы.
pub async fn defer_message(
    orchestrator: &ChatOrchestrator,
    payloads: &PendingPayloads,
    msg: PendingTgMessage,
) -> anyhow::Result<()> {
    let chat_id = msg.chat_id;
    payloads.lock().await.insert(chat_id, msg);
    telegram_state::set_pending_after_pause(&orchestrator.pool, chat_id, true).await?;
    Ok(())
}

/// Забрать отложенное сообщение и сбросить флаг ожидания.
pub async fn take_deferred(
    orchestrator: &ChatOrchestrator,
    payloads: &PendingPayloads,
    chat_id: i64,
) -> anyhow::Result<Option<PendingTgMessage>> {
    telegram_state::set_pending_after_pause(&orchestrator.pool, chat_id, false).await?;
    Ok(payloads.lock().await.remove(&chat_id))
}

/// Новое сообщение, пришедшее в чат, пока отложенный ответ ждал окончания паузы.
#[derive(Debug, Clone)]
pub struct CatchupMessage {
    pub external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub text: String,
    pub from_owner: bool,
    pub tg_user_id: String,
    pub tg_username: Option<String>,
    pub display_name: Option<String>,
    pub received_at: DateTime<Utc>,
}

/// Результат сверки истории перед повторной генерацией отложенного ответа.
#[derive(Debug, Clone)]
pub struct CatchupOutcome {
    pub new_texts: Vec<String>,
    pub owner_took_over: bool,
    pub reply_to_external_id: Option<i64>,
    pub last_external_msg_id: Option<i64>,
}

/// Записать пришедшую во время паузы историю в SQLite и решить, нужен ли ещё ответ.
///
/// Ручная реплика владелицы ставит `ManualPause` через `record_owner_override`,
/// поэтому отложенный ответ модели больше не отправляется. Остальные реплики
/// попадают в общий контекст и получают явный `reply_to_message_id`.
pub async fn catchup_and_reconcile(
    orchestrator: &ChatOrchestrator,
    pending: &PendingTgMessage,
    fresh: Vec<CatchupMessage>,
) -> anyhow::Result<CatchupOutcome> {
    let owner_external_id = if orchestrator.cfg.owner.telegram_user_id != 0 {
        orchestrator.cfg.owner.telegram_user_id.to_string()
    } else {
        orchestrator.cfg.owner.canonical_person_id.clone()
    };
    let mut outcome = CatchupOutcome {
        new_texts: Vec::new(),
        owner_took_over: false,
        reply_to_external_id: None,
        last_external_msg_id: None,
    };
    let mut seen = Vec::new();
    let mut fresh: Vec<_> = fresh
        .into_iter()
        .filter(|msg| msg.external_msg_id > pending.external_msg_id && !msg.text.trim().is_empty())
        .collect();
    fresh.sort_by_key(|msg| msg.external_msg_id);

    for msg in fresh {
        if seen.contains(&msg.external_msg_id) {
            continue;
        }
        seen.push(msg.external_msg_id);
        let text = msg.text.trim();

        if msg.from_owner {
            let saved = orchestrator
                .record_owner_override(&owner_external_id, pending.chat_id, text, msg.received_at)
                .await?;
            outcome.owner_took_over |= saved.is_some();
        } else {
            let exists: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM messages WHERE channel = 'telegram' \
                 AND external_msg_id = ?1 AND role = 'user' LIMIT 1",
            )
            .bind(msg.external_msg_id)
            .fetch_optional(&orchestrator.pool)
            .await?;
            if exists.is_none() {
                let (user, person, _) = persona_core::db::get_or_create_user(
                    &orchestrator.pool,
                    ChannelKind::Telegram,
                    &msg.tg_user_id,
                    msg.tg_username.as_deref(),
                    msg.display_name.as_deref(),
                )
                .await?;
                persona_core::db::insert_message(
                    &orchestrator.pool,
                    &NewMessage {
                        person_id: &person.id,
                        user_id: &user.id,
                        session_id: None,
                        channel: ChannelKind::Telegram,
                        external_msg_id: Some(msg.external_msg_id),
                        reply_to_message_id: msg.reply_to_external_id,
                        role: "user",
                        content: text,
                        raw_llm_output: None,
                        reasoning_trace: None,
                        reasoning_mode: None,
                        latency_ms: None,
                        tokens_out: None,
                        owner_override: false,
                    },
                )
                .await?;
            }
        }

        outcome.new_texts.push(text.to_string());
        outcome.reply_to_external_id = Some(msg.external_msg_id);
        outcome.last_external_msg_id = Some(msg.external_msg_id);
    }
    Ok(outcome)
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cfg = Arc::new(
        AppConfig::load(&cli.config)
            .with_context(|| format!("не удалось загрузить конфиг '{}'", cli.config.display()))?,
    );

    if !cfg.telegram.enabled {
        info!("persona-tg-bot: telegram.enabled = false, выход без подключения");
        return Ok(());
    }

    // ВАЖНО: открываем SqliteSession (libsql) СТРОГО ДО init_sqlite_pool (sqlx),
    // чтобы избежать конфликта глобальной конфигурации sqlite3_config (flags = 21).
    let preopened_session = if cfg.telegram.userbot_enabled {
        let session_path = Path::new(&cfg.telegram.session_db_path);
        if let Some(parent) = session_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("не удалось создать '{}'", parent.display()))?;
        }
        Some(Arc::new(
            grammers_session::storages::SqliteSession::open(session_path)
                .await
                .context("ошибка открытия grammers-сессии")?,
        ))
    } else {
        None
    };

    let pool = init_sqlite_pool(Path::new(&cfg.server.database_path))
        .await
        .context("ошибка инициализации SQLite WAL")?;
    let orchestrator = ChatOrchestrator::new((*cfg).clone(), pool)
        .context("ошибка инициализации ChatOrchestrator")?;
    orchestrator.memory.init_storage().await;

    let debouncer = Arc::new(TgDebouncer::new(
        cfg.telegram.debounce_min_secs,
        cfg.telegram.debounce_max_secs,
    ));
    let payloads: PendingPayloads = Arc::new(Mutex::new(HashMap::new()));
    let proactive_lock: ProactiveLock = Arc::new(Mutex::new(()));

    let bot_handle = if cfg.telegram.bot_api_enabled {
        let bot_cfg = Arc::clone(&cfg);
        let bot_orchestrator = orchestrator.clone();
        let bot_debouncer = Arc::clone(&debouncer);
        let bot_payloads = Arc::clone(&payloads);
        let bot_proactive = Arc::clone(&proactive_lock);
        Some(tokio::spawn(async move {
            bot_api::run_bot_api(
                bot_cfg,
                bot_orchestrator,
                bot_debouncer,
                bot_payloads,
                bot_proactive,
            )
            .await
        }))
    } else {
        info!("persona-tg-bot: Bot API-контур отключён (bot_api_enabled = false)");
        None
    };

    let userbot_handle = if let Some(session) = preopened_session {
        let tg_cfg = Arc::clone(&cfg);
        let tg_orchestrator = orchestrator.clone();
        let tg_debouncer = Arc::clone(&debouncer);
        let tg_payloads = Arc::clone(&payloads);
        let tg_proactive = Arc::clone(&proactive_lock);
        Some(tokio::spawn(async move {
            mtproto::run_userbot(
                tg_cfg,
                tg_orchestrator,
                tg_debouncer,
                tg_payloads,
                tg_proactive,
                session,
            )
            .await
        }))
    } else {
        info!("persona-tg-bot: MTProto Userbot-контур отключён (userbot_enabled = false)");
        None
    };

    if let Some(handle) = bot_handle {
        handle
            .await
            .context("Bot API-контур завершился аварийно")??;
    }
    if let Some(handle) = userbot_handle {
        handle
            .await
            .context("MTProto-контур завершился аварийно")??;
    }
    Ok(())
}
