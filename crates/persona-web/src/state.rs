// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Состояние сервера `persona-web`, встроенные ассеты (`rust-embed`) и проверка сессий.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use persona_core::{config::AppConfig, orchestrator::ChatOrchestrator};
use persona_security::{
    middleware::{extract_session_cookie, generate_csp_nonce, security_headers},
    rate_limit::SecurityGate,
    session::{VerifiedSession, verify_origin_headers, verify_session},
};
use rust_embed::Embed;
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePool;

#[derive(Embed)]
#[folder = "assets/"]
pub struct EmbeddedAssets;

#[derive(Clone)]
pub struct WebState {
    pub cfg: Arc<AppConfig>,
    pub pool: SqlitePool,
    pub orchestrator: ChatOrchestrator,
    pub security: SecurityGate,
    pub dav_feed_token: String,
}

pub type WebError = (StatusCode, axum::Json<Value>);

pub fn web_err(status: StatusCode, msg: impl std::fmt::Display) -> WebError {
    (status, axum::Json(json!({ "error": msg.to_string() })))
}

pub fn attach_security_headers(mut resp: Response) -> Response {
    let nonce = generate_csp_nonce();
    for (k, v) in security_headers(&nonce) {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            resp.headers_mut().insert(name, val);
        }
    }
    resp
}

pub fn user_agent_str(headers: &HeaderMap) -> &str {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
}

pub fn check_origin(headers: &HeaderMap, public_origin: &str) -> Result<(), WebError> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let sfs = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    verify_origin_headers(origin, sfs, public_origin).map_err(|e| web_err(StatusCode::FORBIDDEN, e))
}

pub async fn authenticate_request(
    st: &WebState,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<VerifiedSession, WebError> {
    let cookie_hdr = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let token = extract_session_cookie(cookie_hdr)
        .ok_or_else(|| web_err(StatusCode::UNAUTHORIZED, "отсутствует сессионная cookie"))?;
    let ua = user_agent_str(headers);
    verify_session(&st.pool, &token, peer.ip(), ua)
        .await
        .map_err(|e| web_err(StatusCode::UNAUTHORIZED, e))
}

pub fn serve_embedded_file(path: &str) -> Response {
    let Some(file) = EmbeddedAssets::get(path) else {
        return attach_security_headers((StatusCode::NOT_FOUND, "not found").into_response());
    };
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let resp = (
        [(header::CONTENT_TYPE, mime.as_ref())],
        file.data.into_owned(),
    )
        .into_response();
    attach_security_headers(resp)
}
