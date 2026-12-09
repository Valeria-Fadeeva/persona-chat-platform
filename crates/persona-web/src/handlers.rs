// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! HTTP-обработчики `persona-web`.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use chrono::Utc;
use persona_core::{
    dav_export::{
        AdminContact, CalendarEventType, LifeTask, NewCalendarEvent, NewLifeTask, NewWheelDomain,
        WheelDomain, create_calendar_event, create_life_task, create_wheel_domain,
        delete_life_task, delete_wheel_domain, get_calendar_event, get_or_build_contact_card,
        list_all_contact_cards, list_all_contacts_with_modes, list_calendar_events,
        list_life_tasks, list_wheel_domains, normalize_birth_date, render_ics, render_ics_feed,
        render_vcard, render_vcf_bundle, set_calendar_event_status, update_contact_card,
        update_life_task, update_wheel_domain,
    },
    db::{ChannelKind, fetch_recent_messages, get_or_create_user},
    error::CoreError,
    identity_linker::{claim_device_link_code, create_device_link_code, create_web_invite_code},
    telegram_state::{InteractionMode, set_interaction_mode},
    tg_importer::import_telegram_history_file,
    tg_queue,
};
use persona_security::{
    middleware::{format_session_cookie, generate_csp_nonce, security_headers},
    pow::{PowChallenge, issue_challenge, verify_solution},
    rate_limit::record_security_event,
    session::{
        VerifiedSession, create_session, hash_str_blake3, issue_csrf_token, verify_csrf_token,
    },
    trust::check_honeypot,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::state::{
    EmbeddedAssets, WebError, WebState, attach_security_headers, authenticate_request,
    check_origin, serve_embedded_file, user_agent_str, web_err,
};

/// Добавить стандартные заголовки безопасности с nonce в уже собранный ответ.
fn with_csp_headers(mut resp: Response, nonce: &str) -> Response {
    for (k, v) in security_headers(nonce) {
        if let (Ok(name), Ok(val)) = (
            axum::http::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            resp.headers_mut().insert(name, val);
        }
    }
    resp
}

/// Скрыть панель от всех, кроме владельца: любая ошибка сессии — `404`.
pub async fn require_owner_session(
    st: &WebState,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<VerifiedSession, WebError> {
    let owner_id = st.cfg.owner.canonical_person_id.trim();
    if owner_id.is_empty() {
        return Err(web_err(StatusCode::NOT_FOUND, "not found"));
    }
    let sess = authenticate_request(st, peer, headers)
        .await
        .map_err(|_| web_err(StatusCode::NOT_FOUND, "not found"))?;
    if sess.person_id != owner_id {
        return Err(web_err(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(sess)
}

/// Проверка `Origin` и CSRF для изменяющих административных запросов.
fn verify_admin_csrf(
    st: &WebState,
    headers: &HeaderMap,
    sess: &VerifiedSession,
) -> Result<(), WebError> {
    check_origin(headers, &st.cfg.server.public_origin)?;
    let csrf = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    verify_csrf_token(&st.security.hmac_secret, &sess.session_id, csrf)
        .map_err(|e| web_err(StatusCode::FORBIDDEN, e))
}

fn admin_core_err(e: CoreError) -> WebError {
    if matches!(e, CoreError::Config(_)) {
        web_err(StatusCode::BAD_REQUEST, e)
    } else {
        web_err(StatusCode::INTERNAL_SERVER_ERROR, e)
    }
}

fn apply_optional_string(slot: &mut Option<String>, incoming: Option<Option<String>>) {
    if let Some(value) = incoming {
        *slot = value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
    }
}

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

    with_csp_headers(Html(html).into_response(), &nonce)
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

/// Экспорт карточки контакта в формате vCard 4.0 (только для владельца панели).
pub async fn contact_vcard(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(person_id): Path<String>,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;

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

/// Экспорт события календаря в формате iCalendar 2.0 (только для владельца панели).
pub async fn calendar_event_ics(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let event = get_calendar_event(&st.pool, &event_id)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| web_err(StatusCode::NOT_FOUND, "событие календаря не найдено"))?;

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

/// Ручное создание события календаря владельцем с проверкой Origin и CSRF.
pub async fn create_event(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateCalendarEventRequest>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;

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

/// Страница панели владельца со встроенным `admin.html`.
pub async fn admin_page(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let Some(file) = EmbeddedAssets::get("admin.html") else {
        return Err(web_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing admin.html",
        ));
    };
    let nonce = generate_csp_nonce();
    let html = String::from_utf8_lossy(&file.data).replace("{{CSP_NONCE}}", &nonce);
    Ok(with_csp_headers(Html(html).into_response(), &nonce))
}

pub async fn admin_css(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    Ok(serve_embedded_file("admin.css"))
}

pub async fn admin_script(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    Ok(serve_embedded_file("admin.js"))
}

/// CSRF-токен и `person_id` текущей сессии для инициализации панели.
pub async fn me(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    Ok(attach_security_headers(
        Json(json!({
            "person_id": sess.person_id,
            "csrf_token": issue_csrf_token(&st.security.hmac_secret, &sess.session_id),
        }))
        .into_response(),
    ))
}

pub async fn dav_calendar_feed(
    State(st): State<Arc<WebState>>,
    Path(token): Path<String>,
) -> Result<Response, WebError> {
    if token != st.dav_feed_token {
        return Err(web_err(StatusCode::NOT_FOUND, "not found"));
    }
    let events = list_calendar_events(&st.pool)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let resp = (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/calendar; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"calendar.ics\""),
            ),
        ],
        render_ics_feed(&events),
    )
        .into_response();
    Ok(attach_security_headers(resp))
}

pub async fn dav_contacts_feed(
    State(st): State<Arc<WebState>>,
    Path(token): Path<String>,
) -> Result<Response, WebError> {
    if token != st.dav_feed_token {
        return Err(web_err(StatusCode::NOT_FOUND, "not found"));
    }
    let cards = list_all_contact_cards(&st.pool, &st.cfg.persona.timezone)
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
                HeaderValue::from_static("attachment; filename=\"contacts.vcf\""),
            ),
        ],
        render_vcf_bundle(&cards),
    )
        .into_response();
    Ok(attach_security_headers(resp))
}

pub async fn admin_contacts(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let contacts: Vec<AdminContact> = list_all_contacts_with_modes(&st.pool)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(attach_security_headers(Json(contacts).into_response()))
}

#[derive(Debug, Deserialize)]
pub struct AdminContactUpdate {
    pub full_name: Option<Option<String>>,
    pub birth_date: Option<Option<String>>,
    pub telegram_username: Option<Option<String>>,
    pub phone: Option<Option<String>>,
    pub email: Option<Option<String>>,
    pub city: Option<Option<String>>,
    pub timezone: Option<String>,
    pub detected_gender: Option<String>,
    pub interaction_mode: Option<String>,
    pub interests: Option<Vec<String>>,
    pub notes: Option<Option<String>>,
    #[serde(default)]
    pub clear_pause: bool,
}

pub async fn admin_update_contact(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(person_id): Path<String>,
    Json(req): Json<AdminContactUpdate>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;

    let mut card = get_or_build_contact_card(&st.pool, &person_id, &st.cfg.persona.timezone)
        .await
        .map_err(admin_core_err)?;

    apply_optional_string(&mut card.full_name, req.full_name);
    apply_optional_string(&mut card.telegram_username, req.telegram_username);
    apply_optional_string(&mut card.phone, req.phone);
    apply_optional_string(&mut card.email, req.email);
    apply_optional_string(&mut card.city, req.city);
    if let Some(timezone) = req.timezone {
        let tz = timezone.trim();
        if !tz.is_empty() {
            card.timezone = tz.to_string();
        }
    }
    apply_optional_string(&mut card.notes, req.notes);
    if let Some(value) = req.birth_date {
        let birth = value
            .map(|raw| raw.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(raw) = &birth
            && normalize_birth_date(raw).is_none()
        {
            return Err(web_err(
                StatusCode::BAD_REQUEST,
                "дата рождения должна быть в формате YYYY-MM-DD или --MM-DD",
            ));
        }
        card.birth_date = birth;
    }
    if let Some(interests) = req.interests {
        card.interests = interests;
    }

    let canonical_name = card.full_name.clone();
    let gender = match req.detected_gender.as_deref() {
        Some(value @ ("unknown" | "male" | "female")) => Some(value),
        Some(_) => {
            return Err(web_err(
                StatusCode::BAD_REQUEST,
                "неизвестный detected_gender",
            ));
        }
        None => None,
    };
    if canonical_name.is_some() || gender.is_some() {
        sqlx::query(
            "UPDATE persons SET canonical_name = COALESCE(?2, canonical_name), \
detected_gender = COALESCE(?3, detected_gender), updated_at = ?4 WHERE id = ?1",
        )
        .bind(&person_id)
        .bind(&canonical_name)
        .bind(gender)
        .bind(Utc::now().to_rfc3339())
        .execute(&st.pool)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    let mode = match req.interaction_mode.as_deref() {
        Some(raw) => Some(
            InteractionMode::parse(raw)
                .ok_or_else(|| web_err(StatusCode::BAD_REQUEST, "неизвестный interaction_mode"))?,
        ),
        None => None,
    };
    if req.clear_pause {
        set_interaction_mode(&st.pool, &person_id, InteractionMode::Active, None)
            .await
            .map_err(admin_core_err)?;
    } else if let Some(mode) = mode {
        let pause_until = if mode == InteractionMode::ManualPause {
            Some(Utc::now().timestamp() + 12 * 3600)
        } else {
            None
        };
        set_interaction_mode(&st.pool, &person_id, mode, pause_until)
            .await
            .map_err(admin_core_err)?;
    }

    update_contact_card(&st.pool, &card)
        .await
        .map_err(admin_core_err)?;
    Ok(attach_security_headers(Json(card).into_response()))
}

#[derive(Debug, Deserialize)]
pub struct ImportTgRequest {
    pub content: String,
    pub mode: String,
    pub use_llm_filter: bool,
}

pub async fn admin_import_tg(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ImportTgRequest>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;

    let mode = match req.mode.as_str() {
        "active" => InteractionMode::Active,
        "soft_hold" => InteractionMode::SoftHold,
        _ => {
            return Err(web_err(
                StatusCode::BAD_REQUEST,
                "mode должен быть active или soft_hold",
            ));
        }
    };
    if req.content.trim().is_empty() {
        return Err(web_err(
            StatusCode::BAD_REQUEST,
            "файл экспорта Telegram пуст",
        ));
    }

    let tmp_path = std::env::temp_dir().join(format!("persona-tg-import-{}.jsonl", Uuid::now_v7()));
    tokio::fs::write(&tmp_path, &req.content)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (llm, memory) = if req.use_llm_filter {
        (
            Some(st.orchestrator.llm.as_ref()),
            Some(&st.orchestrator.memory),
        )
    } else {
        (None, None)
    };
    let result =
        import_telegram_history_file(&st.pool, st.cfg.as_ref(), llm, memory, &tmp_path, mode).await;
    let _ = tokio::fs::remove_file(&tmp_path).await;
    let stats = result.map_err(admin_core_err)?;

    Ok(attach_security_headers(Json(stats).into_response()))
}

pub async fn admin_calendar(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let events = list_calendar_events(&st.pool)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let rows =
        sqlx::query("SELECT id, canonical_name FROM persons WHERE canonical_name IS NOT NULL")
            .fetch_all(&st.pool)
            .await
            .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut names = HashMap::with_capacity(rows.len());
    for row in rows {
        let id: String = row
            .try_get("id")
            .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let name: String = row
            .try_get("canonical_name")
            .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        names.insert(id, name);
    }

    let items: Vec<Value> = events
        .into_iter()
        .map(|ev| {
            let person_name = ev.person_id.as_ref().and_then(|id| names.get(id)).cloned();
            json!({
                "id": ev.id,
                "person_id": ev.person_id,
                "person_name": person_name,
                "title": ev.title,
                "description": ev.description,
                "event_type": ev.event_type.as_str(),
                "trigger_at": ev.trigger_at,
                "status": ev.status,
                "context_hint": ev.context_hint,
                "created_at": ev.created_at,
            })
        })
        .collect();

    Ok(attach_security_headers(
        Json(json!({
            "ics_feed_url": format!("/dav/{}/calendar.ics", st.dav_feed_token),
            "vcf_feed_url": format!("/dav/{}/contacts.vcf", st.dav_feed_token),
            "events": items,
        }))
        .into_response(),
    ))
}

pub async fn admin_cancel_event(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    set_calendar_event_status(&st.pool, &event_id, "cancelled")
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(attach_security_headers(
        StatusCode::NO_CONTENT.into_response(),
    ))
}

#[derive(Debug, Deserialize)]
pub struct WheelRequest {
    pub title: String,
    pub current_score: i64,
    pub target_score: i64,
    pub focus_note: Option<String>,
}

pub async fn admin_list_wheel(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let domains: Vec<WheelDomain> = list_wheel_domains(&st.pool)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(attach_security_headers(Json(domains).into_response()))
}

pub async fn admin_create_wheel(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<WheelRequest>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(web_err(
            StatusCode::BAD_REQUEST,
            "название сферы не может быть пустым",
        ));
    }
    let focus_note = req
        .focus_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let domain = create_wheel_domain(
        &st.pool,
        &NewWheelDomain {
            title,
            current_score: req.current_score,
            target_score: req.target_score,
            focus_note,
        },
    )
    .await
    .map_err(admin_core_err)?;
    Ok(attach_security_headers(
        (StatusCode::CREATED, Json(domain)).into_response(),
    ))
}

pub async fn admin_update_wheel(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<WheelRequest>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(web_err(
            StatusCode::BAD_REQUEST,
            "название сферы не может быть пустым",
        ));
    }
    let focus_note = req
        .focus_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    update_wheel_domain(
        &st.pool,
        &id,
        title,
        req.current_score,
        req.target_score,
        focus_note,
    )
    .await
    .map_err(admin_core_err)?;
    Ok(attach_security_headers(
        StatusCode::NO_CONTENT.into_response(),
    ))
}

pub async fn admin_delete_wheel(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    delete_wheel_domain(&st.pool, &id)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(attach_security_headers(
        StatusCode::NO_CONTENT.into_response(),
    ))
}

#[derive(Debug, Deserialize)]
pub struct TaskRequest {
    pub title: String,
    pub domain_id: Option<String>,
    pub details: Option<String>,
    pub due_at: Option<i64>,
    pub priority: i64,
}

#[derive(Debug, Deserialize)]
pub struct TaskStatusRequest {
    pub status: String,
}

pub async fn admin_list_tasks(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let tasks: Vec<LifeTask> = list_life_tasks(&st.pool)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(attach_security_headers(Json(tasks).into_response()))
}

pub async fn admin_create_task(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<TaskRequest>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(web_err(
            StatusCode::BAD_REQUEST,
            "название задачи не может быть пустым",
        ));
    }
    let task = create_life_task(
        &st.pool,
        &NewLifeTask {
            title,
            domain_id: req.domain_id.as_deref().filter(|s| !s.is_empty()),
            details: req
                .details
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            due_at: req.due_at,
            priority: req.priority,
        },
    )
    .await
    .map_err(admin_core_err)?;
    Ok(attach_security_headers(
        (StatusCode::CREATED, Json(task)).into_response(),
    ))
}

pub async fn admin_update_task(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<TaskStatusRequest>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    update_life_task(&st.pool, &id, req.status.trim())
        .await
        .map_err(admin_core_err)?;
    Ok(attach_security_headers(
        StatusCode::NO_CONTENT.into_response(),
    ))
}

pub async fn admin_delete_task(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    delete_life_task(&st.pool, &id)
        .await
        .map_err(|e| web_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(attach_security_headers(
        StatusCode::NO_CONTENT.into_response(),
    ))
}

/// Строка очереди Telegram для административного просмотра (SPEC_9).
#[derive(Debug, Serialize)]
struct AdminTgQueueRow {
    id: i64,
    channel: &'static str,
    chat_id: i64,
    tg_user_id: String,
    text: String,
    status: &'static str,
    wait_reason: &'static str,
    respond_after: i64,
    retry_count: i32,
    skip_reason: Option<String>,
    received_at: String,
}

pub async fn admin_tg_queue(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    require_owner_session(&st, peer, &headers).await?;
    let rows = tg_queue::list_recent(&st.pool)
        .await
        .map_err(admin_core_err)?;
    let view: Vec<AdminTgQueueRow> = rows
        .into_iter()
        .map(|row| AdminTgQueueRow {
            id: row.id,
            channel: row.channel.as_str(),
            chat_id: row.chat_id,
            tg_user_id: row.tg_user_id,
            text: row.text,
            status: row.status.as_str(),
            wait_reason: row.wait_reason.as_str(),
            respond_after: row.respond_after,
            retry_count: row.retry_count,
            skip_reason: row.skip_reason,
            received_at: row.received_at,
        })
        .collect();
    Ok(attach_security_headers(Json(view).into_response()))
}

pub async fn admin_flush_tg_queue(
    State(st): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(chat_id): Path<i64>,
) -> Result<Response, WebError> {
    let sess = require_owner_session(&st, peer, &headers).await?;
    verify_admin_csrf(&st, &headers, &sess)?;
    let flushed = tg_queue::flush_chat(&st.pool, chat_id, Utc::now().timestamp())
        .await
        .map_err(admin_core_err)?;
    Ok(attach_security_headers(
        Json(json!({ "flushed": flushed })).into_response(),
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path as StdPath, PathBuf},
    };

    use axum::{body::to_bytes, http::HeaderName};
    use persona_core::{
        config::AppConfig,
        db::init_sqlite_pool,
        orchestrator::ChatOrchestrator,
        tg_queue::{IncomingMessage, QueueChannel, QueueStatus, WaitReason},
    };
    use persona_security::{
        middleware::SESSION_COOKIE_NAME, rate_limit::SecurityGate,
        session::create_session as create_security_session,
    };

    use super::*;
    use crate::state::WebState;

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("persona-web-tg-queue-{}", Uuid::now_v7()));
        fs::create_dir_all(&root).expect("create temp dir");
        root
    }

    async fn make_state(root: &StdPath) -> Arc<WebState> {
        let mut cfg = AppConfig::load(
            &StdPath::new(env!("CARGO_MANIFEST_DIR")).join("../../config.example.toml"),
        )
        .expect("load example config");
        cfg.server.database_path = root.join("persona.db").to_string_lossy().into_owned();
        cfg.server.prompts_dir = root.to_string_lossy().into_owned();
        cfg.server.system_prompt_file = "persona_system.md".into();
        cfg.owner.canonical_person_id = format!("owner-{}", Uuid::now_v7());
        cfg.validate().expect("test config validates");

        let pool = init_sqlite_pool(StdPath::new(&cfg.server.database_path))
            .await
            .expect("migrate temp sqlite");
        let cfg = Arc::new(cfg);
        let orchestrator =
            ChatOrchestrator::new((*cfg).clone(), pool.clone()).expect("create test orchestrator");
        let security = SecurityGate::new(
            cfg.security.rate_limit_per_ip_per_min,
            cfg.security.rate_limit_per_session_per_min,
            cfg.llm.max_concurrent_slots,
            b"test-hmac-secret".to_vec(),
        );
        Arc::new(WebState {
            cfg,
            pool,
            orchestrator,
            security,
            dav_feed_token: "test-dav".into(),
        })
    }

    fn owner_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{SESSION_COOKIE_NAME}={token}")
                .parse()
                .expect("cookie header"),
        );
        headers.insert(header::USER_AGENT, HeaderValue::from_static("admin-test"));
        headers
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        serde_json::from_slice(&body).expect("json response")
    }

    #[tokio::test]
    async fn admin_tg_queue_lists_owner_rows_and_flushes_pending() {
        let root = temp_root();
        let st = make_state(&root).await;
        let peer: SocketAddr = "127.0.0.1:34567".parse().expect("peer");
        let now = Utc::now().to_rfc3339();
        let owner_ext_id = format!("owner-ext-{}", Uuid::now_v7());
        let user_id = Uuid::now_v7().to_string();

        sqlx::query(
            "INSERT INTO persons (id, canonical_name, detected_gender, gender_confidence, notes, \
             created_at, updated_at) VALUES (?1, ?2, 'unknown', 0.0, NULL, ?3, ?3)",
        )
        .bind(&st.cfg.owner.canonical_person_id)
        .bind("Владелица")
        .bind(&now)
        .execute(&st.pool)
        .await
        .expect("insert owner person");

        sqlx::query(
            "INSERT INTO users (id, person_id, channel, external_id, tg_username, display_name, \
             created_at, last_seen_at, trust_score, is_banned, ban_reason) \
             VALUES (?1, ?2, 'web', ?3, NULL, NULL, ?4, ?4, 100, 0, NULL)",
        )
        .bind(&user_id)
        .bind(&st.cfg.owner.canonical_person_id)
        .bind(&owner_ext_id)
        .bind(&now)
        .execute(&st.pool)
        .await
        .expect("insert owner user");

        let (token, session_id) =
            create_security_session(&st.pool, &user_id, peer.ip(), "admin-test", 1)
                .await
                .expect("create owner session");

        let chat_id = 10_001_i64;
        let inserted = tg_queue::enqueue_incoming(
            &st.pool,
            IncomingMessage {
                channel: QueueChannel::Mtproto,
                chat_id,
                chat_type: "private",
                tg_user_id: &owner_ext_id,
                tg_username: None,
                display_name: None,
                external_msg_id: 101,
                reply_to_external_id: None,
                text: "первая пачка",
                status: QueueStatus::Pending,
                wait_reason: WaitReason::OwnerIntervention,
                respond_after: Utc::now().timestamp() + 3_600,
                received_at: &now,
            },
        )
        .await
        .expect("enqueue queue row");
        assert!(inserted);

        let response = admin_tg_queue(
            State(Arc::clone(&st)),
            ConnectInfo(peer),
            owner_headers(&token),
        )
        .await
        .expect("list queue");
        assert_eq!(response.status(), StatusCode::OK);
        let listed = response_json(response).await;
        assert_eq!(listed.as_array().map(Vec::len), Some(1));
        assert_eq!(listed[0]["chat_id"], chat_id);
        assert_eq!(listed[0]["status"], "pending");
        assert_eq!(listed[0]["wait_reason"], "owner_intervention");

        let mut post_headers = owner_headers(&token);
        post_headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:8080"),
        );
        post_headers.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static("same-origin"),
        );
        post_headers.insert(
            HeaderName::from_static("x-csrf-token"),
            issue_csrf_token(&st.security.hmac_secret, &session_id)
                .parse()
                .expect("csrf header"),
        );

        let response = admin_flush_tg_queue(
            State(Arc::clone(&st)),
            ConnectInfo(peer),
            post_headers,
            Path(chat_id),
        )
        .await
        .expect("flush queue");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["flushed"], 1);

        let response = admin_tg_queue(State(st), ConnectInfo(peer), owner_headers(&token))
            .await
            .expect("list queue after flush");
        let listed = response_json(response).await;
        let respond_after = listed[0]["respond_after"].as_i64().expect("respond_after");
        assert!(respond_after <= Utc::now().timestamp());

        let _ = fs::remove_dir_all(root);
    }
}
