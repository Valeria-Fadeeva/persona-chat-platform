// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Полнодуплексный WebSocket `/ws/chat` с буферизацией серии коротких сообщений
//! (`debounce_window_ms`), проверкой `Input Guard`, трансляцией статуса `typing`
//! и поочерёдной отправкой баблов ответа.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    extract::{
        ConnectInfo, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::Response,
};
use chrono::Utc;
use persona_core::{
    db::{ChannelKind, now_iso},
    orchestrator::IncomingTurn,
};
use persona_security::{
    input_guard::{GuardVerdict, inspect_user_input},
    rate_limit::record_security_event,
    session::{VerifiedSession, hash_str_blake3},
    trust::{TrustAction, evaluate_trust_policy},
};
use serde::Deserialize;
use serde_json::json;

use crate::state::{WebError, WebState, authenticate_request, check_origin};

#[derive(Debug, Deserialize)]
struct WsClientPayload {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    reply_to_message_id: Option<i64>,
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    check_origin(&headers, &st.cfg.server.public_origin)?;
    let sess = authenticate_request(&st, peer, &headers).await?;
    let max_body = st.cfg.server.max_body_bytes;
    Ok(ws
        .max_message_size(max_body)
        .max_frame_size(max_body)
        .on_upgrade(move |socket| handle_socket(socket, st, peer, sess)))
}

async fn send_json(socket: &mut WebSocket, val: serde_json::Value) -> bool {
    socket
        .send(Message::Text(val.to_string().into()))
        .await
        .is_ok()
}

async fn handle_socket(
    mut socket: WebSocket,
    st: Arc<WebState>,
    peer: SocketAddr,
    sess: VerifiedSession,
) {
    let ip_hash = hash_str_blake3(&peer.ip().to_string());
    let debounce = Duration::from_millis(st.cfg.server.debounce_window_ms.min(6000));

    let external_user_id: String =
        sqlx::query_scalar("SELECT external_id FROM users WHERE id = ?1")
            .bind(&sess.user_id)
            .fetch_optional(&st.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| sess.user_id.clone());

    while let Some(Ok(msg)) = socket.recv().await {
        let Message::Text(raw_txt) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };

        let Ok(first) = serde_json::from_str::<WsClientPayload>(&raw_txt) else {
            let _ = send_json(
                &mut socket,
                json!({ "type": "error", "message": "неверный формат JSON" }),
            )
            .await;
            continue;
        };
        if first.kind != "message" {
            continue;
        }

        if st.security.check_session_rate(&sess.session_id).is_err() {
            let _ = send_json(
                &mut socket,
                json!({ "type": "error", "message": "Слишком частая отправка сообщений, подожди немного" }),
            )
            .await;
            continue;
        }

        // Буферизация серии быстрых сообщений подряд в окне `debounce_window_ms`
        let mut combined_parts = vec![first.text];
        let mut reply_to = first.reply_to_message_id;
        let deadline = tokio::time::Instant::now() + debounce;

        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, socket.recv()).await {
                Ok(Some(Ok(Message::Text(more_txt)))) => {
                    if let Ok(extra) = serde_json::from_str::<WsClientPayload>(&more_txt)
                        && extra.kind == "message"
                        && !extra.text.trim().is_empty()
                    {
                        combined_parts.push(extra.text);
                        if reply_to.is_none() {
                            reply_to = extra.reply_to_message_id;
                        }
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return,
                _ => break,
            }
        }

        let joined_raw = combined_parts.join("\n");
        let clean_text = match inspect_user_input(&joined_raw, st.cfg.server.max_message_chars) {
            GuardVerdict::Allow { sanitized_text } => sanitized_text,
            GuardVerdict::Reject {
                reason,
                score_delta,
                level,
            } => {
                let new_score = record_security_event(
                    &st.pool,
                    &ip_hash,
                    Some(&sess.user_id),
                    level,
                    reason,
                    score_delta,
                    st.cfg.security.ban_trust_threshold,
                    None,
                )
                .await
                .unwrap_or(sess.trust_score);
                let _ = send_json(
                    &mut socket,
                    json!({ "type": "error", "message": "Сообщение отклонено фильтром безопасности" }),
                )
                .await;
                if new_score < st.cfg.security.ban_trust_threshold {
                    break;
                }
                continue;
            }
        };

        // Проверка поведенческого скоринга (tarpit / ban)
        match evaluate_trust_policy(
            sess.trust_score,
            st.cfg.security.tarpit_trust_threshold,
            st.cfg.security.ban_trust_threshold,
        ) {
            TrustAction::Ban => break,
            TrustAction::Tarpit(delay) => tokio::time::sleep(delay).await,
            TrustAction::Allow => {}
        }

        let Ok(_permit) = st.security.llm_slots.clone().acquire_owned().await else {
            let _ = send_json(
                &mut socket,
                json!({ "type": "error", "message": "Сервер перегружен" }),
            )
            .await;
            continue;
        };

        // 1. Сначала ставим две галочки "прочитано" (✓✓), затем включаем "печатает..."
        let _ = send_json(&mut socket, json!({ "type": "read_ack" })).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = send_json(&mut socket, json!({ "type": "typing", "active": true })).await;

        let turn = IncomingTurn {
            channel: ChannelKind::Web,
            external_user_id: external_user_id.clone(),
            tg_username: None,
            display_name: None,
            external_msg_id: None,
            reply_to_message_id: reply_to,
            session_id: Some(sess.session_id.clone()),
            text: clean_text.clone(),
            timestamp: Utc::now(),
            passed_input_guard: true,
        };

        match st.orchestrator.process_turn(turn).await {
            Ok(resp) => {
                let _ = send_json(
                    &mut socket,
                    json!({
                        "type": "user_ack",
                        "message": {
                            "id": resp.user_message_id,
                            "role": "user",
                            "content": clean_text,
                            "reply_to_message_id": reply_to,
                            "created_at": now_iso(),
                        }
                    }),
                )
                .await;

                if resp.bubbles.is_empty() {
                    let _ =
                        send_json(&mut socket, json!({ "type": "typing", "active": false })).await;
                }

                for (idx, bubble) in resp.bubbles.into_iter().enumerate() {
                    if idx > 0 {
                        let _ = send_json(&mut socket, json!({ "type": "typing", "active": true }))
                            .await;
                    }
                    tokio::time::sleep(bubble.typing_duration).await;
                    let ok = send_json(
                        &mut socket,
                        json!({
                            "type": "bubble",
                            "message": {
                                "id": bubble.message_id,
                                "role": "assistant",
                                "content": bubble.text,
                                "reply_to_message_id": bubble.reply_to_message_id,
                                "created_at": now_iso(),
                            }
                        }),
                    )
                    .await;
                    if !ok {
                        return;
                    }
                }
            }
            Err(e) => {
                tracing::warn!("ChatOrchestrator error: {e}");
                let _ = send_json(&mut socket, json!({ "type": "typing", "active": false })).await;
                let _ = send_json(
                    &mut socket,
                    json!({ "type": "error", "message": "Не удалось получить ответ, попробуй ещё раз" }),
                )
                .await;
            }
        }
    }
}
