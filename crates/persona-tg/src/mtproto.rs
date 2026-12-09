// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! MTProto Userbot-контур на `grammers`: инкогнито-вход, поток обновлений,
//! перехват исходящих реплик владельца и отправка ответов через того же пользователя.
//!
//! SPEC_9: цикл чтения `updates` только принимает сообщения и пишет их в
//! `tg_message_queue`; генерация и отправка живут в отдельном диспетчере с тиком 1 с.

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
    orchestrator::ChatOrchestrator,
    telegram_state,
    tg_queue::{self, IncomingMessage, QueueChannel, QueueStatus, WaitReason},
};
use tokio::{sync::Mutex, time::sleep};
use tracing::{info, warn};

use crate::{
    CatchupMessage, LlmSemaphore, ProactiveLock, catchup_and_reconcile,
    connector::{self, ActiveTelegramTransport},
    debouncer::{PendingTgMessage, TgChatType},
    generate_telegram_reply, note_sent_reply, queue, scheduler,
};

/// Кэш `PeerRef` для отложенных сообщений, ключ — `chat_id`.
type PeerRefs = Arc<Mutex<HashMap<i64, PeerRef>>>;

/// `msg_id`, отправленные этим Userbot, чтобы не считать их перехватом владельца.
type SentMsgIds = Arc<Mutex<HashSet<i64>>>;

/// Набор уже принятых в обработку входящих `(chat_id, msg_id)` для защиты от дублей.
type SeenInMsgs = Arc<Mutex<HashSet<(i64, i64)>>>;

/// Отмена фонового раннера/диспетчера при выходе из сессии (в том числе по ошибке).
struct RunnerGuard(tokio::task::JoinHandle<()>);

impl Drop for RunnerGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Через 12 секунд после любого пробуждения диспетчера возвращаем «не в сети».
struct OfflineGuard(Client);

impl Drop for OfflineGuard {
    fn drop(&mut self) {
        let client = self.0.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(12)).await;
            let _ = client.invoke(&UpdateStatus { offline: true }).await;
        });
    }
}

pub async fn run_userbot(
    cfg: Arc<AppConfig>,
    orchestrator: ChatOrchestrator,
    proactive_lock: ProactiveLock,
    llm_sem: LlmSemaphore,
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
        let proactive_lock = Arc::clone(&proactive_lock);
        let llm_sem = Arc::clone(&llm_sem);
        let session = Arc::clone(&session);
        let api_hash = api_hash.clone();
        let phone = phone.clone();
        async move {
            run_userbot_once(
                cfg,
                orchestrator,
                proactive_lock,
                llm_sem,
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
    proactive_lock: ProactiveLock,
    llm_sem: LlmSemaphore,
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
    let me_id = me.raw.id();
    info!(
        "persona-tg: активен MTProto-аккаунт id={} (username={:?})",
        me_id,
        me.username()
    );

    let peer_refs: PeerRefs = Arc::new(Mutex::new(HashMap::new()));
    let sent_msg_ids: SentMsgIds = Arc::new(Mutex::new(HashSet::new()));
    let seen_in_msgs: SeenInMsgs = Arc::new(Mutex::new(HashSet::new()));

    // Диспетчер живёт отдельно: `updates.next()` больше не конкурирует с таймерами.
    let (dispatch_err_tx, mut dispatch_err_rx) = tokio::sync::oneshot::channel::<anyhow::Error>();
    let dispatcher = {
        let cfg = Arc::clone(&cfg);
        let orchestrator = orchestrator.clone();
        let client = client.clone();
        let proactive_lock = Arc::clone(&proactive_lock);
        let llm_sem = Arc::clone(&llm_sem);
        let peer_refs = Arc::clone(&peer_refs);
        let sent_msg_ids = Arc::clone(&sent_msg_ids);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            let mut proactive_ticker = tokio::time::interval(Duration::from_secs(60));
            let mut failures = 0u32;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match dispatch_due(
                            &cfg,
                            &orchestrator,
                            &client,
                            &peer_refs,
                            &sent_msg_ids,
                            &llm_sem,
                            request_timeout,
                        )
                        .await
                        {
                            Ok(()) => failures = 0,
                     Err(err) => {
                         failures += 1;
                         warn!("persona-tg: ошибка диспетчера MTProto: {err:#}");
                         if failures >= 3 {
                             let _ = dispatch_err_tx.send(
                                 err.context("3 неудачные отправки MTProto подряд"),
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
                }
            }
        })
    };
    let _dispatcher_guard = RunnerGuard(dispatcher);
    let mut updates = tokio::time::timeout(
        request_timeout,
        client.stream_updates(pool.updates, UpdatesConfiguration { catch_up: true }),
    )
    .await
    .context("stream_updates по таймауту")?
    .map_err(|err| anyhow::anyhow!("stream_updates: {err}"))?;
    info!("persona-tg: MTProto Userbot-контур запущен (SQLite-очередь + 15s catch_up)");
    loop {
        let next_res = tokio::select! {
            biased;
            res = &mut dispatch_err_rx => {
                if let Ok(err) = res {
                    let _ = updates.sync_update_state().await;
                    return Err(err);
                }
                return Ok(());
            }
            step = tokio::time::timeout(Duration::from_secs(15), updates.next()) => step,
        };
        let update = match next_res {
            Ok(Ok(upd)) => upd,
            Ok(Err(err)) => {
                let _ = updates.sync_update_state().await;
                return Err(err).context("поток обновлений MTProto");
            }
            Err(_) => {
                // Каждые 15 секунд тишины синхронизируем state и возвращаем Ok(()),
                // чтобы reconnect_loop пересоздал SenderPool с catch_up: true (updates.getDifference).
                let _ = updates.sync_update_state().await;
                return Ok(());
            }
        };
        let _ = updates.sync_update_state().await;
        let cfg = Arc::clone(&cfg);
        let orchestrator = orchestrator.clone();
        let peer_refs = Arc::clone(&peer_refs);
        let sent_msg_ids = Arc::clone(&sent_msg_ids);
        let seen_in_msgs = Arc::clone(&seen_in_msgs);
        tokio::spawn(async move {
            if let Err(err) = handle_update(
                &cfg,
                &orchestrator,
                me_id,
                &peer_refs,
                &sent_msg_ids,
                &seen_in_msgs,
                update,
            )
            .await
            {
                warn!("persona-tg: ошибка обработки обновления MTProto: {err:#}");
            }
        });
    }
}
async fn handle_update(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    me_id: i64,
    peer_refs: &PeerRefs,
    sent_msg_ids: &SentMsgIds,
    seen_in_msgs: &SeenInMsgs,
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
        // SPEC_9: владелица ответила сама — накопленная пачка больше не отправляется.
        queue::mark_owner_takeover(&orchestrator.pool, QueueChannel::Mtproto, chat_id).await?;
        return Ok(());
    }
    let msg_id = message.id() as i64;
    if !seen_in_msgs.lock().await.insert((chat_id, msg_id)) {
        return Ok(());
    }
    let Some(tg_user_id) = message
        .sender_id()
        .and_then(|peer| peer.bot_api_dialog_id())
        .map(|id| id.to_string())
    else {
        return Ok(());
    };
    // SPEC_9: сервисный аккаунт и собственные сообщения не уходят в очередь.
    if tg_user_id == "777000" || tg_user_id == me_id.to_string() {
        return Ok(());
    }
    let (tg_username, display_name) = match message.sender() {
        Some(Peer::User(user)) => {
            if user.is_bot() {
                return Ok(());
            }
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
    let now = Utc::now();
    let decision =
        queue::classify_incoming(cfg, &orchestrator.pool, chat_id, &tg_user_id, text, now).await?;
    let inserted = queue::enqueue(
        &orchestrator.pool,
        QueueChannel::Mtproto,
        chat_id,
        channel_type.as_str(),
        &tg_user_id,
        tg_username.as_deref(),
        display_name.as_deref(),
        msg_id,
        message.reply_to_message_id().map(i64::from),
        text,
        decision,
        now,
    )
    .await?;
    if inserted {
        info!(
            "persona-tg: входящее (MTProto) от {tg_user_id} chat={chat_id} msg={msg_id} → {}",
            decision.wait_reason.as_str()
        );
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
async fn dispatch_due(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
    client: &Client,
    peer_refs: &PeerRefs,
    sent_msg_ids: &SentMsgIds,
    llm_sem: &LlmSemaphore,
    request_timeout: Duration,
) -> anyhow::Result<()> {
    let now_ts = Utc::now().timestamp();
    let rows =
        tg_queue::claim_due_chat_batch(&orchestrator.pool, QueueChannel::Mtproto, now_ts).await?;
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
    let Some(peer_ref) = resolve_peer_ref(client, peer_refs, chat_id).await? else {
        tg_queue::requeue_batch_on_error(
            &orchestrator.pool,
            &ids,
            queue::retry_respond_after(rows[0].retry_count, now_ts),
        )
        .await?;
        return Ok(());
    };
    // Фаза 3 SPEC_9: «в сети» и две галочки только когда пачка реально взята в работу.
    let _ = client.invoke(&UpdateStatus { offline: false }).await;
    let _ = client.mark_as_read(peer_ref).await;
    let _ = client.mark_as_read(peer_ref).await;
    let _offline_guard = OfflineGuard(client.clone());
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
        let fresh = fetch_catchup(
            cfg,
            orchestrator,
            client,
            peer_ref,
            &pending,
            sent_msg_ids,
            request_timeout,
        )
        .await?;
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
    let mut last_bot_msg_id = None;
    let mut sent_any = false;
    for bubble in planned {
        let _ = client.invoke(&UpdateStatus { offline: false }).await;
        let _ = client
            .action(peer_ref)
            .oneshot(SendMessageTypingAction {})
            .await;
        sleep(Duration::from_millis(bubble.typing_ms)).await;
        match send_text(
            client,
            peer_ref,
            sent_msg_ids,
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
                warn!("persona-tg: отправка MTProto прервана: {err:#}");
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
/// История, прочитанная после паузы/повтора, тоже фиксируется в очереди.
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
                channel: QueueChannel::Mtproto,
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
/// Прочитать хвост истории чата, чтобы не отвечать на уже устаревший контекст.
async fn fetch_catchup(
    cfg: &AppConfig,
    orchestrator: &ChatOrchestrator,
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
    let known_max = tg_queue::max_known_external_msg_id(
        &orchestrator.pool,
        QueueChannel::Mtproto,
        pending.chat_id,
    )
    .await?
    .unwrap_or(pending.external_msg_id);
    let mut iter = client.iter_messages(peer_ref).limit(50);
    let mut fresh = Vec::new();
    while let Some(message) = tokio::time::timeout(request_timeout, iter.next())
        .await
        .context("чтение истории MTProto по таймауту")??
    {
        let msg_id = message.id() as i64;
        if msg_id <= known_max {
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
