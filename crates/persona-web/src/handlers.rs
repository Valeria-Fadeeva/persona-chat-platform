// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! HTTP-обработчики `persona-web`.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use persona_core::{
    dav_export::{
        CalendarEventType, NewCalendarEvent, create_calendar_event, get_calendar_event,
        get_or_build_contact_card, render_ics, render_vcard,
    },
    db::{ChannelKind, fetch_recent_messages, get_or_create_user},
    error::CoreError,
    identity_linker::{claim_device_link_code, create_device_link_code, create_web_invite_code},
};
use persona_security::{
    middleware::{format_session_cookie, generate_csp_nonce, security_headers},
    pow::{PowChallenge, issue_challenge, verify_solution},
    rate_limit::record_security_event,
    session::{create_session, hash_str_blake3, issue_csrf_token, verify_csrf_token},
    trust::check_honeypot,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::state::{
    EmbeddedAssets, WebError, WebState, attach_security_headers, authenticate_request,
    check_origin, serve_embedded_file, user_agent_str, web_err,
};

pub async fn index_page(State(st): State<Arc<WebState>>) -> Response {
    let Some(file) = EmbeddedAssets::get("index.html") else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "missing index.html").into_response();
    };
    let nonce = generate_csp_nonce();
    let first_letter = st
        .cfg
        .persona
        .name
        .trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "А".to_string());

    let html = String::from_utf8_lossy(&file.data)
        .replace("{{CSP_NONCE}}", &nonce)
        .replace("{{PERSONA_NAME}}", &st.cfg.persona.name)
        .replace("{{PERSONA_LETTER}}", &first_letter)
        .replace("{{PERSONA_AGE}}", &st.cfg.persona.age.to_string())
        .replace("{{PERSONA_LOCATION}}", &st.cfg.persona.location_label)
        .replace("{{PERSONA_BIO}}", &st.cfg.persona.bio);

    let mut resp = Html(html).into_response();
    for (k, v) in security_headers(&nonce) {
        if let (Ok(name), Ok(val)) = (
            axum::http::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            resp.headers_mut().insert(name, val);
        }
    }
    resp
}

pub async fn favicon() -> Response {
    serve_embedded_file("avatar.png")
}

pub async fn static_asset(Path(path): Path<String>) -> Response {
    let clean = path.trim_start_matches('/');
    if clean.contains("..") {
        return attach_security_headers((StatusCode::BAD_REQUEST, "invalid path").into_response());
    }
    serve_embedded_file(clean)
}

pub async fn session_challenge(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Response, WebError> {
    let ip_key = peer.ip().to_string();
    st.security
        .check_ip_rate(&ip_key)
        .map_err(|_| web_err(StatusCode::TOO_MANY_REQUESTS, "слишком много запросов"))?;

    let ch = issue_challenge(
        &st.security.hmac_secret,
        st.cfg.security.pow_default_difficulty_bits,
    );
    Ok(attach_security_headers(Json(ch).into_response()))
}

#[derive(Debug, Deserialize)]
pub struct SessionInitRequest {
    pub challenge: PowChallenge,
    pub nonce: u64,
    #[serde(default)]
    pub honeypot: Option<String>,
}

pub async fn session_init(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<SessionInitRequest>,
) -> Result<Response, WebError> {
    check_origin(&headers, &st.cfg.server.public_origin)?;
    let ip_str = peer.ip().to_string();
    let ip_hash = hash_str_blake3(&ip_str);
    st.security
        .check_ip_rate(&ip_str)
        .map_err(|_| web_err(StatusCode::TOO_MANY_REQUESTS, "слишком много запросов"))?;

    if check_honeypot(req.honeypot.as_deref()) {
        let _ = record_security_event(
            &st.pool,
            &ip_hash,
            None,
            6,
            "honeypot_triggered",
            -50,
            st.cfg.security.ban_trust_threshold,
            None,
        )
        .await;
        return Err(web_err(
            StatusCode::FORBIDDEN,
            "проверка антибота не пройдена",
        ));
    }

    if let Err(e) = verify_solution(&st.security.hmac_secret, &req.challenge, req.nonce) {
        let _ = record_security_event(
            &st.pool,
            &ip_hash,
            None,
            4,
            "invalid_pow",
            -15,
            st.cfg.security.ban_trust_threshold,
            None,
        )
        .await;
        return Err(web_err(StatusCode::BAD_REQUEST, e));
    }

    let guest_ext_id = Uuid::now_v7().to_string();
    let (user, person, _) =
        get_or_create_user(&st.pool, ChannelKind::Web, &guest_ext_id, None, None)
            .await
            .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let ua = user_agent_str(&headers);
    let max_age_secs = st.cfg.security.session_ttl_hours * 3600;
    let (raw_token, session_id) = create_session(
        &st.pool,
        &user.id,
        peer.ip(),
        ua,
        st.cfg.security.session_ttl_hours,
    )
    .await
    .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let csrf_token = issue_csrf_token(&st.security.hmac_secret, &session_id);
    let is_https = st.cfg.server.public_origin.starts_with("https://");
    let cookie_val = format_session_cookie(&raw_token, max_age_secs, is_https);

    let mut resp = Json(json!({
        "session_id": session_id,
        "person_id": person.id,
        "csrf_token": csrf_token,
    }))
    .into_response();

    if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    Ok(attach_security_headers(resp))
}

pub async fn get_history(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    let sess = authenticate_request(&st, peer, &headers).await?;
    let msgs = fetch_recent_messages(&st.pool, &sess.person_id, st.cfg.server.history_limit)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let csrf_token = issue_csrf_token(&st.security.hmac_secret, &sess.session_id);

    Ok(attach_security_headers(
        Json(json!({
            "persona_name": st.cfg.persona.name,
            "persona_age": st.cfg.persona.age,
            "persona_location": st.cfg.persona.location_label,
            "persona_bio": st.cfg.persona.bio,
            "person_id": sess.person_id,
            "csrf_token": csrf_token,
            "messages": msgs,
        }))
        .into_response(),
    ))
}

pub async fn create_tg_link(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    check_origin(&headers, &st.cfg.server.public_origin)?;
    let sess = authenticate_request(&st, peer, &headers).await?;
    let csrf = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    verify_csrf_token(&st.security.hmac_secret, &sess.session_id, csrf)
        .map_err(|e| web_err(StatusCode::FORBIDDEN, e))?;

    let link = create_web_invite_code(
        &st.pool,
        &sess.person_id,
        &sess.user_id,
        &st.cfg.persona.tg_username,
        &st.cfg.identity_linker,
    )
    .await
    .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(attach_security_headers(Json(link).into_response()))
}

pub async fn health_check(State(st): State<Arc<WebState>>) -> Response {
    let db_ok = sqlx::query("SELECT 1").execute(&st.pool).await.is_ok();
    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    attach_security_headers(
        (
            status,
            Json(json!({ "status": if db_ok { "ok" } else { "degraded" } })),
        )
            .into_response(),
    )
}

pub async fn create_device_link(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    check_origin(&headers, &st.cfg.server.public_origin)?;
    let sess = authenticate_request(&st, peer, &headers).await?;
    let csrf = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    verify_csrf_token(&st.security.hmac_secret, &sess.session_id, csrf)
        .map_err(|e| web_err(StatusCode::FORBIDDEN, e))?;

    let link = create_device_link_code(&st.pool, &sess.person_id, &sess.user_id)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(attach_security_headers(Json(link).into_response()))
}

#[derive(Debug, Deserialize)]
pub struct ClaimDeviceLinkRequest {
    pub code: String,
}

pub async fn claim_device_link(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ClaimDeviceLinkRequest>,
) -> Result<Response, WebError> {
    check_origin(&headers, &st.cfg.server.public_origin)?;
    let sess = authenticate_request(&st, peer, &headers).await?;
    let csrf = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    verify_csrf_token(&st.security.hmac_secret, &sess.session_id, csrf)
        .map_err(|e| web_err(StatusCode::FORBIDDEN, e))?;

    let canonical_person_id = claim_device_link_code(&st.pool, &sess.person_id, &req.code)
        .await
        .map_err(|e| {
            let status = match e {
                CoreError::Database(_) | CoreError::Migration(_) | CoreError::Io(_) => {
                    StatusCode::INTERNAL_SERVER_ERROR
                }
                _ => StatusCode::BAD_REQUEST,
            };
            web_err(status, e)
        })?;

    Ok(attach_security_headers(
        Json(json!({ "person_id": canonical_person_id, "status": "linked" })).into_response(),
    ))
}

/// Экспорт карточки контакта в формате vCard 4.0.
pub async fn contact_vcard(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(person_id): Path<String>,
) -> Result<Response, WebError> {
    let sess = authenticate_request(&st, peer, &headers).await?;
    if person_id != sess.person_id {
        return Err(web_err(
            StatusCode::FORBIDDEN,
            "доступ к чужой карточке контакта запрещён",
        ));
    }

    let card = get_or_build_contact_card(&st.pool, &person_id, &st.cfg.persona.timezone)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let resp = (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/vcard; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"contact.vcf\""),
            ),
        ],
        render_vcard(&card),
    )
        .into_response();

    Ok(attach_security_headers(resp))
}

/// Экспорт события календаря в формате iCalendar 2.0.
pub async fn calendar_event_ics(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
) -> Result<Response, WebError> {
    let sess = authenticate_request(&st, peer, &headers).await?;
    let event = get_calendar_event(&st.pool, &event_id)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| web_err(StatusCode::NOT_FOUND, "событие календаря не найдено"))?;
    if event
        .person_id
        .as_deref()
        .is_some_and(|pid| pid != sess.person_id)
    {
        return Err(web_err(
            StatusCode::FORBIDDEN,
            "доступ к чужому событию календаря запрещён",
        ));
    }

    let resp = (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/calendar; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"event.ics\""),
            ),
        ],
        render_ics(&event),
    )
        .into_response();

    Ok(attach_security_headers(resp))
}

#[derive(Debug, Deserialize)]
pub struct CreateCalendarEventRequest {
    /// `null` — личное напоминание владельца без привязки к собеседнику.
    pub person_id: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub event_type: CalendarEventType,
    /// Unix timestamp (секунды) срабатывания.
    pub trigger_at: i64,
    pub context_hint: Option<String>,
}

/// Ручное создание события календаря с проверкой Origin, сессии и CSRF.
pub async fn create_event(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateCalendarEventRequest>,
) -> Result<Response, WebError> {
    check_origin(&headers, &st.cfg.server.public_origin)?;
    let sess = authenticate_request(&st, peer, &headers).await?;
    let csrf = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    verify_csrf_token(&st.security.hmac_secret, &sess.session_id, csrf)
        .map_err(|e| web_err(StatusCode::FORBIDDEN, e))?;

    if let Some(person_id) = &req.person_id
        && person_id != &sess.person_id
    {
        return Err(web_err(
            StatusCode::FORBIDDEN,
            "нельзя создать событие для другого собеседника",
        ));
    }
    let title = req.title.trim();
    if title.is_empty() {
        return Err(web_err(
            StatusCode::BAD_REQUEST,
            "заголовок события не может быть пустым",
        ));
    }

    let event = create_calendar_event(
        &st.pool,
        &NewCalendarEvent {
            person_id: req.person_id.as_deref(),
            title,
            description: req.description.as_deref(),
            event_type: req.event_type,
            trigger_at: req.trigger_at,
            context_hint: req.context_hint.as_deref(),
        },
    )
    .await
    .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(attach_security_headers(
        (StatusCode::CREATED, Json(event)).into_response(),
    ))
}
