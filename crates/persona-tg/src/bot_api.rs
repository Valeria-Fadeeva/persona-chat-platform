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
    types::{ChatAction, ChatId, MessageId, ReplyParameters, UpdateKind},
};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::{
    CatchupMessage, PendingPayloads, ProactiveLock, catchup_and_reconcile, connector,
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

    connector::reconnect_loop(&cfg.telegram.proxy, "Bot API", |transport| {
        let cfg = Arc::clone(&cfg);
        let orchestrator = orchestrator.clone();
        let debouncer = Arc::clone(&debouncer);
        let payloads = Arc::clone(&payloads);
        let proactive_lock = Arc::clone(&proactive_lock);
        let token = token.clone();
        async move {
            run_bot_api_once(
                cfg,
                orchestrator,
                debouncer,
                payloads,
                proactive_lock,
                token,
                transport,
            )
            .await
        }
    })
    .await
}

async fn run_bot_api_once(
    cfg: Arc<AppConfig>,
    orchestrator: ChatOrchestrator,
    debouncer: Arc<TgDebouncer>,
    payloads: PendingPayloads,
    proactive_lock: ProactiveLock,
    token: String,
    transport: connector::ActiveTelegramTransport,
) -> anyhow::Result<()> {
    let request_timeout = Duration::from_secs(cfg.telegram.proxy.request_timeout_secs);
    let mut client_builder = reqwest::Client::builder().timeout(request_timeout);
    if cfg.telegram.proxy.apply_to_bot_api
        && let Some(uri) = transport.proxy_uri.as_deref()
    {
        client_builder = client_builder.proxy(reqwest::Proxy::all(uri)?);
    }
    let bot = Bot::with_client(token, client_builder.build()?);
    let _transport = transport;
    let mut offset = 0i32;
    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    let mut proactive_ticker = tokio::time::interval(Duration::from_secs(60));
    let mut dispatch_failures = 0u32;
    let poll_timeout = request_timeout + Duration::from_secs(10);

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
                    dispatch_failures += 1;
                    warn!("persona-tg: ошибка отложенной отправки (Bot API): {err:#}");
                    if dispatch_failures >= 3 {
                        return Err(err).context("3 неудачные отправки Bot API подряд");
                    }
                } else {
                    dispatch_failures = 0;
                }
            }
            _ = proactive_ticker.tick() => {
                let _guard = proactive_lock.lock().await;
                match scheduler::collect_due_proactive_messages(&cfg, &orchestrator).await {
                    Ok(messages) => {
                        for (chat_id, text) in messages {
                            if let Err(err) = send_text(
                                &bot,
                                ChatId(chat_id),
                                &text,
                                None,
                                request_timeout,
                            )
                            .await
                            {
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
            updates = tokio::time::timeout(
                poll_timeout,
                bot.get_updates().offset(offset).timeout(10),
            ) => {
                let updates = match updates {
                    Ok(Ok(updates)) => updates,
                    Ok(Err(err)) => return Err(err).context("getUpdates в Telegram Bot API"),
                    Err(_) => return Err(anyhow::anyhow!("getUpdates по таймауту")),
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
                        reply_to_external_id: msg.reply_to_message().map(|reply| reply.id.0 as i64),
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
    deliver(
        cfg,
        orchestrator,
        bot,
        Duration::from_secs(cfg.telegram.proxy.request_timeout_secs),
        batch,
    )
    .await
}

async fn deliver(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    bot: &Bot,
    request_timeout: Duration,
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
    let mut reply_to = batch.reply_to_external_id;
    deliver_reply(orchestrator, &batch, &person_id, bubbles, |bubble| {
        let bot = bot.clone();
        let reply_to = reply_to.take();
        async move {
            let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
            sleep(bubble.typing_duration).await;
            send_text(&bot, chat_id, &bubble.text, reply_to, request_timeout).await
        }
    })
    .await
}

async fn send_text(
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
    reply_to: Option<i64>,
    request_timeout: Duration,
) -> anyhow::Result<Option<i64>> {
    for attempt in 0..3 {
        let mut request = bot.send_message(chat_id, text);
        if let Some(reply_id) = reply_to {
            request = request.reply_parameters(ReplyParameters::new(MessageId(reply_id as i32)));
        }
        match tokio::time::timeout(request_timeout, request).await {
            Ok(Ok(message)) => return Ok(Some(message.id.0 as i64)),
            Ok(Err(err)) => {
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
            Err(_) if attempt == 2 => {
                return Err(anyhow::anyhow!(
                    "sendMessage в Telegram Bot API по таймауту"
                ));
            }
            Err(_) => sleep(Duration::from_secs(1)).await,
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
    let request_timeout = Duration::from_secs(cfg.telegram.proxy.request_timeout_secs);
    for chat in telegram_state::due_pending_chats(&orchestrator.pool, now).await? {
        let Some(msg) = take_deferred(orchestrator, payloads, chat.chat_id).await? else {
            continue;
        };
        let fresh = fetch_catchup(bot, &msg, request_timeout).await?;
        let outcome = catchup_and_reconcile(orchestrator, &msg, fresh).await?;
        if outcome.owner_took_over {
            info!(
                "persona-tg: владелица ответила в чате {} до истечения паузы, отложенный ответ отменён",
                chat.chat_id
            );
            continue;
        }
        let Some(mut batch) = debouncer.push_and_wait(msg).await else {
            continue;
        };
        if !outcome.new_texts.is_empty() {
            batch.combined_text =
                format!("{}\n{}", batch.combined_text, outcome.new_texts.join("\n"));
            batch.reply_to_external_id = outcome.reply_to_external_id;
            batch.last_external_msg_id = outcome
                .last_external_msg_id
                .unwrap_or(batch.last_external_msg_id);
        }
        deliver(cfg, orchestrator, bot, request_timeout, batch).await?;
    }
    Ok(())
}

/// Прочитать свежие сообщения чата через `getUpdates` без сдвига offset.
async fn fetch_catchup(
    bot: &Bot,
    pending: &PendingTgMessage,
    request_timeout: Duration,
) -> anyhow::Result<Vec<CatchupMessage>> {
    let updates = tokio::time::timeout(request_timeout, bot.get_updates().offset(0).timeout(0))
        .await
        .context("getUpdates (catchup) по таймауту")?
        .context("getUpdates (catchup) в Telegram Bot API")?;
    let mut fresh = Vec::new();
    for update in updates {
        let UpdateKind::Message(msg) = update.kind else {
            continue;
        };
        if msg.chat.id.0 != pending.chat_id || msg.id.0 as i64 <= pending.external_msg_id {
            continue;
        }
        let Some(text) = msg.text() else {
            continue;
        };
        let text = incoming_text(text);
        if text.is_empty() {
            continue;
        }
        let sender = msg.from.as_ref();
        fresh.push(CatchupMessage {
            external_msg_id: msg.id.0 as i64,
            reply_to_external_id: msg.reply_to_message().map(|reply| reply.id.0 as i64),
            text,
            from_owner: false,
            tg_user_id: sender
                .map(|user| user.id.0.to_string())
                .unwrap_or_else(|| pending.tg_user_id.clone()),
            tg_username: sender.and_then(|user| user.username.clone()),
            display_name: sender
                .map(|user| {
                    format!(
                        "{} {}",
                        user.first_name,
                        user.last_name.as_deref().unwrap_or("")
                    )
                    .trim()
                    .to_string()
                })
                .filter(|name| !name.is_empty()),
            received_at: Utc::now(),
        });
    }
    fresh.sort_by_key(|message| message.external_msg_id);
    Ok(fresh)
}
