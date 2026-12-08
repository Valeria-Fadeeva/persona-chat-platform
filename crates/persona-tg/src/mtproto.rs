// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! MTProto Userbot-контур на `grammers`: инкогнито-вход, поток обновлений,
//! перехват исходящих реплик владельца и отправка ответов через того же пользователя.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use chrono::Utc;
use grammers_client::{
    Client,
    message::InputMessage,
    peer::Peer,
    tl::{functions::account::UpdateStatus, types::SendMessageTypingAction},
    update::Update,
};
use grammers_mtsender::{ConnectionParams, InvocationError, SenderPool, UpdatesConfiguration};
use grammers_session::{
    storages::SqliteSession,
    types::{PeerKind, PeerRef},
};
use persona_core::{
    config::{AppConfig, TelegramConfig},
    orchestrator::{ActorRole, ChatOrchestrator},
    telegram_state,
};
use tokio::{sync::Mutex, time::sleep};
use tracing::{info, warn};

use crate::{
    CatchupMessage, PendingPayloads, ProactiveLock, catchup_and_reconcile,
    connector::{self, ActiveTelegramTransport},
    debouncer::{MergedTgBatch, PendingTgMessage, TgChatType, TgDebouncer},
    defer_message, deliver_reply, generate_telegram_reply, note_sent_reply, scheduler,
    take_deferred,
};

/// Кэш `PeerRef` для отложенных сообщений, ключ — `chat_id`.
type PeerRefs = Arc<Mutex<HashMap<i64, PeerRef>>>;

/// `msg_id`, отправленные этим Userbot, чтобы не считать их перехватом владельца.
type SentMsgIds = Arc<Mutex<HashSet<i64>>>;

/// Отмена фонового раннера пула при выходе из сессии (в том числе по ошибке).
struct RunnerGuard(tokio::task::JoinHandle<()>);

impl Drop for RunnerGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub async fn run_userbot(
    cfg: Arc<AppConfig>,
    orchestrator: ChatOrchestrator,
    debouncer: Arc<TgDebouncer>,
    payloads: PendingPayloads,
    proactive_lock: ProactiveLock,
    session: Arc<SqliteSession>,
) -> anyhow::Result<()> {
    let api_id =
        TelegramConfig::resolve_secret(cfg.telegram.api_id_env.as_deref(), "TELEGRAM_API_ID")?
            .parse::<i32>()
            .context("TELEGRAM_API_ID должен быть целым числом")?;
    let api_hash =
        TelegramConfig::resolve_secret(cfg.telegram.api_hash_env.as_deref(), "TELEGRAM_API_HASH")?;
    let phone =
        TelegramConfig::resolve_secret(cfg.telegram.phone_env.as_deref(), "TELEGRAM_PHONE")?;

    connector::reconnect_loop(&cfg.telegram.proxy, "MTProto", |transport| {
        let cfg = Arc::clone(&cfg);
        let orchestrator = orchestrator.clone();
        let debouncer = Arc::clone(&debouncer);
        let payloads = Arc::clone(&payloads);
        let proactive_lock = Arc::clone(&proactive_lock);
        let session = Arc::clone(&session);
        let api_hash = api_hash.clone();
        let phone = phone.clone();
        async move {
            run_userbot_once(
                cfg,
                orchestrator,
                debouncer,
                payloads,
                proactive_lock,
                session,
                api_id,
                api_hash,
                phone,
                transport,
            )
            .await
        }
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_userbot_once(
    cfg: Arc<AppConfig>,
    orchestrator: ChatOrchestrator,
    debouncer: Arc<TgDebouncer>,
    payloads: PendingPayloads,
    proactive_lock: ProactiveLock,
    session: Arc<SqliteSession>,
    api_id: i32,
    api_hash: String,
    phone: String,
    transport: ActiveTelegramTransport,
) -> anyhow::Result<()> {
    let request_timeout = Duration::from_secs(cfg.telegram.proxy.request_timeout_secs);
    let connection_params = ConnectionParams {
        proxy_url: transport.proxy_uri.clone(),
        ..ConnectionParams::default()
    };
    let pool = SenderPool::with_configuration(Arc::clone(&session), api_id, connection_params);
    let client = Client::new(pool.handle);
    let _runner = RunnerGuard(tokio::spawn(pool.runner.run()));
    let _transport = transport;

    if !tokio::time::timeout(request_timeout, client.is_authorized())
        .await
        .context("is_authorized по таймауту")??
    {
        let login_token = client.request_login_code(&phone, &api_hash).await?;
        info!("persona-tg: введите код подтверждения Telegram для {phone}");
        let mut code = String::new();
        std::io::stdin()
            .read_line(&mut code)
            .context("ошибка чтения кода подтверждения")?;
        match client.sign_in(&login_token, code.trim()).await {
            Ok(_) => {}
            Err(grammers_client::SignInError::PasswordRequired(password_token)) => {
                let password = TelegramConfig::resolve_secret(
                    cfg.telegram.password_2fa_env.as_deref(),
                    "TELEGRAM_2FA_PASSWORD",
                )?;
                client
                    .check_password(password_token, password.as_bytes())
                    .await
                    .context("ошибка проверки облачного пароля 2FA")?;
            }
            Err(err) => return Err(err).context("ошибка входа по коду Telegram"),
        }
        info!("persona-tg: MTProto-сессия авторизована как пользователь");
    }

    let me = tokio::time::timeout(request_timeout, client.get_me())
        .await
        .context("get_me по таймауту")?
        .context("не удалось получить профиль текущего MTProto-аккаунта")?;
    info!(
        "persona-tg: активен MTProto-аккаунт id={} (username={:?})",
        me.raw.id(),
        me.username()
    );

    let mut updates = tokio::time::timeout(
        request_timeout,
        client.stream_updates(pool.updates, UpdatesConfiguration { catch_up: true }),
    )
    .await
    .context("stream_updates по таймауту")?
    .map_err(|err| anyhow::anyhow!("stream_updates: {err}"))?;

    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    let mut proactive_ticker = tokio::time::interval(Duration::from_secs(60));
    let peer_refs: PeerRefs = Arc::new(Mutex::new(HashMap::new()));
    let sent_msg_ids: SentMsgIds = Arc::new(Mutex::new(HashSet::new()));
    let mut dispatch_failures = 0u32;

    info!("persona-tg: MTProto Userbot-контур запущен");
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if let Err(err) = dispatch_due(
                    &cfg,
                    &orchestrator,
                    &client,
                    &debouncer,
                    &payloads,
                    &peer_refs,
                    &sent_msg_ids,
                )
                .await
                {
                    dispatch_failures += 1;
                    warn!("persona-tg: ошибка отложенной отправки (MTProto): {err:#}");
                    if dispatch_failures >= 3 {
                        return Err(err).context("3 неудачные отправки MTProto подряд");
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
                            match resolve_peer_ref(&client, &peer_refs, chat_id).await {
                                Ok(Some(peer_ref)) => {
                                    if let Err(err) = send_text(
                                        &client,
                                        peer_ref,
                                        &sent_msg_ids,
                                        &text,
                                        None,
                                        request_timeout,
                                    )
                                    .await
                                    {
                                        warn!(
                                            "persona-tg: proactive ping (MTProto) в чат {chat_id}: {err:#}"
                                        );
                                    }
                                }
                                Ok(None) => {
                                    warn!(
                                        "persona-tg: proactive ping: чат {chat_id} не найден в MTProto"
                                    );
                                }
                                Err(err) => {
                                    warn!(
                                        "persona-tg: proactive ping: peer {chat_id}: {err:#}"
                                    );
                                }
                            }
                        }
                    }
                    Err(err) => {
                        warn!("persona-tg: proactive scheduler (MTProto): {err:#}");
                    }
                }
            }

            () = tokio::time::sleep(Duration::from_secs(15)) => {
                let _ = updates.sync_update_state().await;
                let _ = tokio::time::timeout(request_timeout, client.get_me()).await;
            }

            update = updates.next() => {
                let update = update.context("поток обновлений MTProto")?;
                let cfg = Arc::clone(&cfg);
                let orchestrator = orchestrator.clone();
                let debouncer = Arc::clone(&debouncer);
                let payloads = Arc::clone(&payloads);
                let peer_refs = Arc::clone(&peer_refs);
                let sent_msg_ids = Arc::clone(&sent_msg_ids);
                let client = client.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_update(
                        &cfg,
                        &orchestrator,
                        &client,
                        &debouncer,
                        &payloads,
                        &peer_refs,
                        &sent_msg_ids,
                        update,
                    )
                    .await
                    {
                        warn!("persona-tg: ошибка обработки обновления MTProto: {err:#}");
                    }
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_update(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    client: &Client,
    debouncer: &TgDebouncer,
    payloads: &PendingPayloads,
    peer_refs: &PeerRefs,
    sent_msg_ids: &SentMsgIds,
    update: Update,
) -> anyhow::Result<()> {
    let Update::NewMessage(message) = update else {
        return Ok(());
    };
    let text = message.text();
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let Some(chat_id) = message.peer_id().bot_api_dialog_id() else {
        return Ok(());
    };
    let channel_type = match message.peer_id().kind() {
        PeerKind::User => TgChatType::Private,
        PeerKind::Chat => TgChatType::Group,
        PeerKind::Channel => TgChatType::Channel,
    };

    if message.outgoing() {
        let msg_id = message.id() as i64;
        if sent_msg_ids.lock().await.remove(&msg_id) {
            return Ok(());
        }
        // Перехват работает только в личных диалогах с собеседниками
        if channel_type != TgChatType::Private {
            return Ok(());
        }
        if let Some(peer) = message.peer()
            && let Ok(Some(peer_ref)) = peer.to_ref().await
        {
            peer_refs.lock().await.insert(chat_id, peer_ref);
        }
        let external_user_id = if cfg.owner.telegram_user_id != 0 {
            cfg.owner.telegram_user_id.to_string()
        } else {
            cfg.owner.canonical_person_id.clone()
        };
        if external_user_id.is_empty() {
            return Ok(());
        }
        if let Some(interlocutor_person_id) = orchestrator
            .record_owner_override(&external_user_id, chat_id, text, Utc::now())
            .await?
        {
            telegram_state::upsert_telegram_chat(
                &orchestrator.pool,
                chat_id,
                &interlocutor_person_id,
                channel_type.as_str(),
                None,
            )
            .await?;
        }
        return Ok(());
    }

    let Some(tg_user_id) = message
        .sender_id()
        .and_then(|peer| peer.bot_api_dialog_id())
        .map(|id| id.to_string())
    else {
        return Ok(());
    };
    let (tg_username, display_name) = match message.sender() {
        Some(Peer::User(user)) => {
            let display_name = format!(
                "{} {}",
                user.first_name().unwrap_or(""),
                user.last_name().unwrap_or("")
            )
            .trim()
            .to_string();
            (
                user.username().map(str::to_string),
                Some(display_name).filter(|name| !name.is_empty()),
            )
        }
        _ => (None, None),
    };
    let peer_ref = match message.peer() {
        Some(peer) => peer
            .to_ref()
            .await
            .map_err(|err| anyhow::anyhow!("to_ref: {err}"))?,
        None => None,
    };
    let Some(peer_ref) = peer_ref else {
        return Ok(());
    };
    peer_refs.lock().await.insert(chat_id, peer_ref);

    let msg = PendingTgMessage {
        tg_user_id,
        chat_id,
        channel_type,
        tg_username,
        display_name,
        external_msg_id: message.id() as i64,
        reply_to_external_id: message.reply_to_message_id().map(i64::from),
        text: text.to_string(),
        received_at: Utc::now(),
    };

    if crate::chat_is_paused(orchestrator, chat_id).await? {
        defer_message(orchestrator, payloads, msg).await?;
        return Ok(());
    }

    info!(
        "persona-tg: входящее сообщение (MTProto) от {} (chat_id={})",
        msg.tg_user_id, chat_id
    );

    let Some(batch) = debouncer.push_and_wait(msg).await else {
        return Ok(());
    };
    let request_timeout = Duration::from_secs(cfg.telegram.proxy.request_timeout_secs);
    deliver(
        cfg,
        orchestrator,
        client,
        peer_ref,
        Arc::clone(sent_msg_ids),
        request_timeout,
        batch,
    )
    .await
}

async fn deliver(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    client: &Client,
    peer_ref: PeerRef,
    sent_msg_ids: SentMsgIds,
    request_timeout: Duration,
    batch: MergedTgBatch,
) -> anyhow::Result<()> {
    // 1. Включаем статус "в сети" и ставим две галочки "прочитано"
    let _ = client.invoke(&UpdateStatus { offline: false }).await;
    let _ = client.mark_as_read(peer_ref).await;

    let (person_id, bubbles) = generate_telegram_reply(orchestrator, batch.clone()).await?;
    if bubbles.is_empty() {
        note_sent_reply(
            orchestrator,
            &batch,
            &person_id,
            ActorRole::for_identity(&cfg.owner, &person_id, Some(&batch.tg_user_id)),
            None,
            false,
        )
        .await?;
        let client_off = client.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(10)).await;
            let _ = client_off.invoke(&UpdateStatus { offline: true }).await;
        });
        return Ok(());
    }
    let mut reply_to = batch.reply_to_external_id;
    let res = deliver_reply(orchestrator, &batch, &person_id, bubbles, |bubble| {
        let client = client.clone();
        let sent_msg_ids = Arc::clone(&sent_msg_ids);
        let reply_to = reply_to.take();
        async move {
            let _ = client.invoke(&UpdateStatus { offline: false }).await;
            let _ = client
                .action(peer_ref)
                .oneshot(SendMessageTypingAction {})
                .await;
            sleep(bubble.typing_duration).await;
            send_text(
                &client,
                peer_ref,
                &sent_msg_ids,
                &bubble.text,
                reply_to,
                request_timeout,
            )
            .await
        }
    })
    .await;

    // 2. Через 12 секунд после отправки ответа уходим из "в сети"
    let client_off = client.clone();
    tokio::spawn(async move {
        sleep(Duration::from_secs(12)).await;
        let _ = client_off.invoke(&UpdateStatus { offline: true }).await;
    });
    res
}

async fn send_text(
    client: &Client,
    peer_ref: PeerRef,
    sent_msg_ids: &SentMsgIds,
    text: &str,
    reply_to: Option<i64>,
    request_timeout: Duration,
) -> anyhow::Result<Option<i64>> {
    for attempt in 0..3 {
        let mut input = InputMessage::new().text(text);
        if let Some(reply_id) = reply_to {
            input = input.reply_to(Some(reply_id as i32));
        }
        match tokio::time::timeout(request_timeout, client.send_message(peer_ref, input)).await {
            Ok(Ok(message)) => {
                let msg_id = message.id() as i64;
                sent_msg_ids.lock().await.insert(msg_id);
                return Ok(Some(msg_id));
            }
            Ok(Err(InvocationError::Rpc(err))) if err.name == "FLOOD_WAIT" => {
                sleep(Duration::from_secs(u64::from(err.value.unwrap_or(1)))).await;
            }
            Ok(Err(err)) if attempt == 2 => return Err(err).context("sendMessage в MTProto"),
            Ok(Err(_)) => sleep(Duration::from_secs(1)).await,
            Err(_) if attempt == 2 => {
                return Err(anyhow::anyhow!("sendMessage в MTProto по таймауту"));
            }
            Err(_) => sleep(Duration::from_secs(1)).await,
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_due(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    client: &Client,
    debouncer: &TgDebouncer,
    payloads: &PendingPayloads,
    peer_refs: &PeerRefs,
    sent_msg_ids: &SentMsgIds,
) -> anyhow::Result<()> {
    let now = Utc::now().timestamp();
    let request_timeout = Duration::from_secs(cfg.telegram.proxy.request_timeout_secs);
    for chat in telegram_state::due_pending_chats(&orchestrator.pool, now).await? {
        let Some(msg) = take_deferred(orchestrator, payloads, chat.chat_id).await? else {
            continue;
        };
        let Some(peer_ref) = peer_refs.lock().await.get(&chat.chat_id).cloned() else {
            continue;
        };
        let fresh =
            fetch_catchup(cfg, client, peer_ref, &msg, sent_msg_ids, request_timeout).await?;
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
        deliver(
            cfg,
            orchestrator,
            client,
            peer_ref,
            Arc::clone(sent_msg_ids),
            request_timeout,
            batch,
        )
        .await?;
    }
    Ok(())
}

/// Прочитать хвост истории чата, чтобы не отвечать на уже устаревший контекст.
async fn fetch_catchup(
    cfg: &AppConfig,
    client: &Client,
    peer_ref: PeerRef,
    pending: &PendingTgMessage,
    sent_msg_ids: &SentMsgIds,
    request_timeout: Duration,
) -> anyhow::Result<Vec<CatchupMessage>> {
    let owner_external_id = if cfg.owner.telegram_user_id != 0 {
        cfg.owner.telegram_user_id.to_string()
    } else {
        cfg.owner.canonical_person_id.clone()
    };
    let mut iter = client.iter_messages(peer_ref).limit(50);
    let mut fresh = Vec::new();
    while let Some(message) = tokio::time::timeout(request_timeout, iter.next())
        .await
        .context("чтение истории MTProto по таймауту")??
    {
        let msg_id = message.id() as i64;
        if msg_id <= pending.external_msg_id {
            continue;
        }
        if message.outgoing() && sent_msg_ids.lock().await.contains(&msg_id) {
            continue;
        }
        let text = message.text().trim().to_string();
        if text.is_empty() {
            continue;
        }
        let (tg_user_id, tg_username, display_name) = if message.outgoing() {
            (owner_external_id.clone(), None, None)
        } else {
            let tg_user_id = message
                .sender_id()
                .and_then(|peer| peer.bot_api_dialog_id())
                .map(|id| id.to_string())
                .unwrap_or_else(|| pending.tg_user_id.clone());
            let (tg_username, display_name) = match message.sender() {
                Some(Peer::User(user)) => {
                    let display_name = format!(
                        "{} {}",
                        user.first_name().unwrap_or(""),
                        user.last_name().unwrap_or("")
                    )
                    .trim()
                    .to_string();
                    (
                        user.username().map(str::to_string),
                        Some(display_name).filter(|name| !name.is_empty()),
                    )
                }
                _ => (None, None),
            };
            (tg_user_id, tg_username, display_name)
        };
        fresh.push(CatchupMessage {
            external_msg_id: msg_id,
            reply_to_external_id: message.reply_to_message_id().map(i64::from),
            text,
            from_owner: message.outgoing(),
            tg_user_id,
            tg_username,
            display_name,
            received_at: Utc::now(),
        });
    }
    Ok(fresh)
}

async fn resolve_peer_ref(
    client: &Client,
    peer_refs: &PeerRefs,
    chat_id: i64,
) -> anyhow::Result<Option<PeerRef>> {
    if let Some(peer_ref) = peer_refs.lock().await.get(&chat_id).cloned() {
        return Ok(Some(peer_ref));
    }

    let mut dialogs = client.iter_dialogs();
    while let Some(dialog) = dialogs.next().await? {
        if dialog.peer_id().bot_api_dialog_id() == Some(chat_id) {
            let Ok(Some(peer_ref)) = dialog.peer().to_ref().await else {
                continue;
            };
            peer_refs.lock().await.insert(chat_id, peer_ref);
            return Ok(Some(peer_ref));
        }
    }
    Ok(None)
}
