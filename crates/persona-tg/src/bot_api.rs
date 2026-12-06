// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Bot API-контур на `teloxide`: polling, deep link `/start TG-XXXX-XXXX`,
//! дебаунс, отправка баблов и обработка ручной паузы.

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use chrono::Utc;
use persona_core::{
    config::{AppConfig, TelegramConfig},
    orchestrator::ChatOrchestrator,
    telegram_state,
};
use teloxide::{
    Bot,
    errors::AsResponseParameters,
    prelude::*,
    types::{ChatAction, ChatId, UpdateKind},
};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::{
    PendingPayloads, ProactiveLock,
    debouncer::{MergedTgBatch, PendingTgMessage, TgDebouncer},
    defer_message, deliver_reply, generate_telegram_reply, note_sent_reply, scheduler,
    take_deferred,
};

/// Извлечь код из `/start TG-XXXX-XXXX`. Для обычного текста вернуть исходный текст.
fn incoming_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("/start") {
        let code = rest.trim();
        if !code.is_empty() {
            return code.to_string();
        }
    }
    trimmed.to_string()
}

pub async fn run_bot_api(
    cfg: Arc<AppConfig>,
    orchestrator: ChatOrchestrator,
    debouncer: Arc<TgDebouncer>,
    payloads: PendingPayloads,
    proactive_lock: ProactiveLock,
) -> anyhow::Result<()> {
    let token = TelegramConfig::resolve_secret(
        cfg.telegram.bot_token_env.as_deref(),
        "TELEGRAM_BOT_TOKEN",
    )?;
    let bot = Bot::new(token);
    let mut offset = 0i32;
    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    let mut proactive_ticker = tokio::time::interval(Duration::from_secs(60));

    info!("persona-tg: Bot API-контур запущен");
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if let Err(err) = dispatch_due(
                    &cfg,
                    &orchestrator,
                    &bot,
                    &debouncer,
                    &payloads,
                )
                .await
                {
                    warn!("persona-tg: ошибка отложенной отправки (Bot API): {err:#}");
                }
            }
            _ = proactive_ticker.tick() => {
                let _guard = proactive_lock.lock().await;
                match scheduler::collect_due_proactive_messages(&cfg, &orchestrator).await {
                    Ok(messages) => {
                        for (chat_id, text) in messages {
                            if let Err(err) = send_text(&bot, ChatId(chat_id), &text).await {
                                warn!(
                                    "persona-tg: proactive ping (Bot API) в чат {chat_id}: {err:#}"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        warn!("persona-tg: proactive scheduler (Bot API): {err:#}");
                    }
                }
            }
            updates = async { bot.get_updates().offset(offset).timeout(10).await } => {
                let updates = match updates {
                    Ok(updates) => updates,
                    Err(err) => {
                        warn!("persona-tg: getUpdates: {err}");
                        sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                };
                for update in updates {
                    offset = update.id.0 as i32 + 1;
                    let UpdateKind::Message(msg) = update.kind else {
                        continue;
                    };
                    let Some(text) = msg.text() else {
                        continue;
                    };
                    let text = incoming_text(text);
                    if text.is_empty() {
                        continue;
                    }
                    let chat_id = msg.chat.id.0;
                    let sender = msg.from.as_ref();
                    let tg_user_id = sender
                        .map(|user| user.id.0.to_string())
                        .unwrap_or_else(|| chat_id.to_string());
                    let tg_username = sender.and_then(|user| user.username.clone());
                    let display_name = sender.map(|user| {
                        format!("{} {}", user.first_name, user.last_name.as_deref().unwrap_or(""))
                            .trim()
                            .to_string()
                    });
                    let msg = PendingTgMessage {
                        tg_user_id,
                        chat_id,
                        channel_type: crate::debouncer::TgChatType::Private,
                        tg_username,
                        display_name: display_name.filter(|name| !name.is_empty()),
                        external_msg_id: msg.id.0 as i64,
                        reply_to_external_id: None,
                        text,
                        received_at: Utc::now(),
                    };

                    let bot = bot.clone();
                    let cfg = Arc::clone(&cfg);
                    let orchestrator = orchestrator.clone();
                    let debouncer = Arc::clone(&debouncer);
                    let payloads = Arc::clone(&payloads);
                    tokio::spawn(async move {
                        if let Err(err) = handle_message(
                            &cfg,
                            &orchestrator,
                            &bot,
                            &debouncer,
                            &payloads,
                            msg,
                        )
                        .await
                        {
                            warn!("persona-tg: ошибка обработки сообщения Bot API: {err:#}");
                        }
                    });
                }
            }
        }
    }
}

async fn handle_message(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    bot: &Bot,
    debouncer: &TgDebouncer,
    payloads: &PendingPayloads,
    msg: PendingTgMessage,
) -> anyhow::Result<()> {
    let chat_id = msg.chat_id;
    if crate::chat_is_paused(orchestrator, chat_id).await? {
        defer_message(orchestrator, payloads, msg).await?;
        return Ok(());
    }

    let Some(batch) = debouncer.push_and_wait(msg).await else {
        return Ok(());
    };
    deliver(cfg, orchestrator, bot, batch).await
}

async fn deliver(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    bot: &Bot,
    batch: MergedTgBatch,
) -> anyhow::Result<()> {
    let (person_id, bubbles) = generate_telegram_reply(orchestrator, batch.clone()).await?;
    if bubbles.is_empty() {
        note_sent_reply(
            orchestrator,
            &batch,
            &person_id,
            persona_core::orchestrator::ActorRole::for_identity(
                &cfg.owner,
                &person_id,
                Some(&batch.tg_user_id),
            ),
            None,
            false,
        )
        .await?;
        return Ok(());
    }
    let chat_id = ChatId(batch.chat_id);
    deliver_reply(orchestrator, &batch, &person_id, bubbles, |bubble| {
        let bot = bot.clone();
        async move {
            let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
            sleep(bubble.typing_duration).await;
            send_text(&bot, chat_id, &bubble.text).await
        }
    })
    .await
}

async fn send_text(bot: &Bot, chat_id: ChatId, text: &str) -> anyhow::Result<Option<i64>> {
    for attempt in 0..3 {
        match bot.send_message(chat_id, text).await {
            Ok(message) => return Ok(Some(message.id.0 as i64)),
            Err(err) => {
                if let Some(wait) = err.retry_after() {
                    warn!(
                        "persona-tg: FLOOD_WAIT {:?}, ждём перед отправкой",
                        wait.duration()
                    );
                    sleep(wait.duration()).await;
                    continue;
                }
                if attempt == 2 {
                    return Err(err).context("sendMessage в Telegram Bot API");
                }
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
    Ok(None)
}

async fn dispatch_due(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    bot: &Bot,
    debouncer: &TgDebouncer,
    payloads: &PendingPayloads,
) -> anyhow::Result<()> {
    let now = Utc::now().timestamp();
    for chat in telegram_state::due_pending_chats(&orchestrator.pool, now).await? {
        let Some(msg) = take_deferred(orchestrator, payloads, chat.chat_id).await? else {
            continue;
        };
        let Some(batch) = debouncer.push_and_wait(msg).await else {
            continue;
        };
        deliver(cfg, orchestrator, bot, batch).await?;
    }
    Ok(())
}
