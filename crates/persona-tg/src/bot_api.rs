// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Bot API-контур на `teloxide`: polling, deep link `/start TG-XXXX-XXXX`,
//! SQLite-очередь сообщений и отправка баблов.
//!
//! SPEC_9: приём `getUpdates` и диспетчер очереди разведены по разным задачам.

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use chrono::Utc;
use persona_core::{
    config::{AppConfig, TelegramConfig},
    orchestrator::ChatOrchestrator,
    telegram_state,
    tg_queue::{self, IncomingMessage, QueueChannel, QueueStatus, WaitReason},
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
    CatchupMessage, LlmSemaphore, ProactiveLock, catchup_and_reconcile, connector,
    debouncer::{PendingTgMessage, TgChatType},
    generate_telegram_reply, note_sent_reply, queue, scheduler,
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
    proactive_lock: ProactiveLock,
    llm_sem: LlmSemaphore,
) -> anyhow::Result<()> {
    let token = TelegramConfig::resolve_secret(
        cfg.telegram.bot_token_env.as_deref(),
        "TELEGRAM_BOT_TOKEN",
    )?;

    connector::reconnect_loop(&cfg.telegram.proxy, "Bot API", |transport| {
        let cfg = Arc::clone(&cfg);
        let orchestrator = orchestrator.clone();
        let proactive_lock = Arc::clone(&proactive_lock);
        let llm_sem = Arc::clone(&llm_sem);
        let token = token.clone();
        async move {
            run_bot_api_once(cfg, orchestrator, proactive_lock, llm_sem, token, transport).await
        }
    })
    .await
}

async fn run_bot_api_once(
    cfg: Arc<AppConfig>,
    orchestrator: ChatOrchestrator,
    proactive_lock: ProactiveLock,
    llm_sem: LlmSemaphore,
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
    let poll_timeout = request_timeout + Duration::from_secs(10);

    let (dispatch_err_tx, mut dispatch_err_rx) = tokio::sync::oneshot::channel::<anyhow::Error>();
    let dispatcher = {
        let cfg = Arc::clone(&cfg);
        let orchestrator = orchestrator.clone();
        let bot = bot.clone();
        let proactive_lock = Arc::clone(&proactive_lock);
        let llm_sem = Arc::clone(&llm_sem);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            let mut proactive_ticker = tokio::time::interval(Duration::from_secs(60));
            let mut failures = 0u32;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match dispatch_due(&orchestrator, &bot, &llm_sem, request_timeout).await
                        {
                            Ok(()) => failures = 0,
                            Err(err) => {
                                failures += 1;
                                warn!("persona-tg: ошибка диспетчера Bot API: {err:#}");
                                if failures >= 3 {
                                    let _ = dispatch_err_tx.send(
                                        err.context("3 неудачные отправки Bot API подряд"),
                                    );
                                    break;
                                }
                            }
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
                }
            }
        })
    };

    info!("persona-tg: Bot API-контур запущен (SQLite-очередь)");
    loop {
        tokio::select! {
            biased;
            res = &mut dispatch_err_rx => {
                if let Ok(err) = res {
                    dispatcher.abort();
                    return Err(err);
                }
            }
            updates = tokio::time::timeout(
                poll_timeout,
                bot.get_updates().offset(offset).timeout(10),
            ) => {
                let updates = match updates {
                    Ok(Ok(updates)) => updates,
                    Ok(Err(err)) => {
                        dispatcher.abort();
                        return Err(err).context("getUpdates в Telegram Bot API");
                    }
                    Err(_) => {
                        dispatcher.abort();
                        return Err(anyhow::anyhow!("getUpdates по таймауту"));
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
                        channel_type: TgChatType::Private,
                        tg_username,
                        display_name: display_name.filter(|name| !name.is_empty()),
                        external_msg_id: msg.id.0 as i64,
                        reply_to_external_id: msg.reply_to_message().map(|reply| reply.id.0 as i64),
                        text,
                        received_at: Utc::now(),
                    };

                    let cfg = Arc::clone(&cfg);
                    let orchestrator = orchestrator.clone();
                    tokio::spawn(async move {
                        if let Err(err) = handle_message(&cfg, &orchestrator, msg).await {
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
    msg: PendingTgMessage,
) -> anyhow::Result<()> {
    let now = Utc::now();
    let decision = queue::classify_incoming(
        cfg,
        &orchestrator.pool,
        msg.chat_id,
        &msg.tg_user_id,
        &msg.text,
        now,
    )
    .await?;
    let inserted = queue::enqueue(
        &orchestrator.pool,
        QueueChannel::BotApi,
        msg.chat_id,
        msg.channel_type.as_str(),
        &msg.tg_user_id,
        msg.tg_username.as_deref(),
        msg.display_name.as_deref(),
        msg.external_msg_id,
        msg.reply_to_external_id,
        &msg.text,
        decision,
        now,
    )
    .await?;
    if inserted {
        info!(
            "persona-tg: входящее (Bot API) от {} chat={} msg={} → {}",
            msg.tg_user_id,
            msg.chat_id,
            msg.external_msg_id,
            decision.wait_reason.as_str()
        );
    }
    Ok(())
}

async fn dispatch_due(
    orchestrator: &ChatOrchestrator,
    bot: &Bot,
    llm_sem: &LlmSemaphore,
    request_timeout: Duration,
) -> anyhow::Result<()> {
    let now_ts = Utc::now().timestamp();
    let rows =
        tg_queue::claim_due_chat_batch(&orchestrator.pool, QueueChannel::BotApi, now_ts).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    let chat_id = rows[0].chat_id;
    if rows
        .iter()
        .any(|row| row.wait_reason == WaitReason::OwnerIntervention)
    {
        telegram_state::set_pending_after_pause(&orchestrator.pool, chat_id, false).await?;
    }

    let mut batch = queue::queued_to_batch(&rows)?;
    let needs_catchup = rows.iter().any(|row| {
        matches!(
            row.wait_reason,
            WaitReason::SleepWindow
                | WaitReason::OwnerIntervention
                | WaitReason::BoundaryCooldown
                | WaitReason::NetworkRetry
        )
    });
    if needs_catchup {
        let pending = PendingTgMessage {
            tg_user_id: batch.tg_user_id.clone(),
            chat_id,
            channel_type: batch.channel_type,
            tg_username: batch.tg_username.clone(),
            display_name: batch.display_name.clone(),
            external_msg_id: batch.last_external_msg_id,
            reply_to_external_id: batch.reply_to_external_id,
            text: batch.combined_text.clone(),
            received_at: batch.timestamp,
        };
        let fresh = fetch_catchup(bot, orchestrator, &pending, request_timeout).await?;
        let outcome = catchup_and_reconcile(orchestrator, &pending, fresh.clone()).await?;
        enqueue_catchup_rows(orchestrator, chat_id, &fresh, now_ts).await?;
        if outcome.owner_took_over {
            tg_queue::mark_batch_skipped(&orchestrator.pool, &ids, "owner_override").await?;
            return Ok(());
        }
        if !outcome.new_texts.is_empty() {
            batch.combined_text =
                format!("{}\n{}", batch.combined_text, outcome.new_texts.join("\n"));
            batch.reply_to_external_id = outcome.reply_to_external_id;
            batch.last_external_msg_id = outcome
                .last_external_msg_id
                .unwrap_or(batch.last_external_msg_id);
        }
    }

    let _permit = llm_sem.acquire().await.context("LLM-семфор отменён")?;
    let generated = generate_telegram_reply(orchestrator, batch.clone()).await?;
    if let Some(reason) = generated.skip_reason {
        tg_queue::mark_batch_skipped(&orchestrator.pool, &ids, reason).await?;
        return Ok(());
    }

    let planned_json = queue::encode_planned_reply(generated.bubbles, batch.reply_to_external_id)?;
    tg_queue::save_planned_reply(&orchestrator.pool, &ids, &planned_json).await?;

    let planned = queue::decode_planned_reply(&planned_json)?;
    let target = ChatId(batch.chat_id);
    let mut last_bot_msg_id = None;
    let mut sent_any = false;
    for bubble in planned {
        let _ = bot.send_chat_action(target, ChatAction::Typing).await;
        sleep(Duration::from_millis(bubble.typing_ms)).await;
        match send_text(
            bot,
            target,
            &bubble.text,
            bubble.reply_to_external_id,
            request_timeout,
        )
        .await
        {
            Ok(Some(msg_id)) => {
                last_bot_msg_id = Some(msg_id);
                sent_any = true;
            }
            Ok(None) => {}
            Err(err) => {
                warn!("persona-tg: отправка Bot API прервана: {err:#}");
                break;
            }
        }
    }

    let sent_at = Utc::now().to_rfc3339();
    if let Some(msg_id) = last_bot_msg_id {
        tg_queue::mark_batch_sent(&orchestrator.pool, &ids, msg_id, &sent_at).await?;
        note_sent_reply(
            orchestrator,
            &batch,
            &generated.person_id,
            last_bot_msg_id,
            sent_any,
        )
        .await?;
    } else {
        tg_queue::requeue_batch_on_error(
            &orchestrator.pool,
            &ids,
            queue::retry_respond_after(rows[0].retry_count, now_ts),
        )
        .await?;
    }
    Ok(())
}

/// История, прочитанная после паузы/повтора, фиксируется в той же очереди.
async fn enqueue_catchup_rows(
    orchestrator: &ChatOrchestrator,
    chat_id: i64,
    fresh: &[CatchupMessage],
    now_ts: i64,
) -> anyhow::Result<()> {
    let received_at = Utc::now().to_rfc3339();
    for msg in fresh {
        tg_queue::enqueue_incoming(
            &orchestrator.pool,
            IncomingMessage {
                channel: QueueChannel::BotApi,
                chat_id,
                chat_type: "private",
                tg_user_id: &msg.tg_user_id,
                tg_username: msg.tg_username.as_deref(),
                display_name: msg.display_name.as_deref(),
                external_msg_id: msg.external_msg_id,
                reply_to_external_id: msg.reply_to_external_id,
                text: &msg.text,
                status: QueueStatus::Skipped,
                wait_reason: WaitReason::ActiveDialog,
                respond_after: now_ts,
                received_at: &received_at,
            },
        )
        .await?;
    }
    Ok(())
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

/// Прочитать свежие сообщения чата через `getUpdates` без сдвига offset.
async fn fetch_catchup(
    bot: &Bot,
    orchestrator: &ChatOrchestrator,
    pending: &PendingTgMessage,
    request_timeout: Duration,
) -> anyhow::Result<Vec<CatchupMessage>> {
    let known_max = tg_queue::max_known_external_msg_id(
        &orchestrator.pool,
        QueueChannel::BotApi,
        pending.chat_id,
    )
    .await?
    .unwrap_or(pending.external_msg_id);
    let updates = tokio::time::timeout(request_timeout, bot.get_updates().offset(0).timeout(0))
        .await
        .context("getUpdates (catchup) по таймауту")?
        .context("getUpdates (catchup) в Telegram Bot API")?;
    let mut fresh = Vec::new();
    for update in updates {
        let UpdateKind::Message(msg) = update.kind else {
            continue;
        };
        if msg.chat.id.0 != pending.chat_id || msg.id.0 as i64 <= known_max {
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
