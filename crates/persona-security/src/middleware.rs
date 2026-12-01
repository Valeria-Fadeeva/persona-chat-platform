// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Уровень 1 и 2 — Заголовки безопасности HTTP (`CSP` с `nonce`, `X-Frame-Options`,
//! `Permissions-Policy`) и формирование защищённой сессионной Cookie.

use rand::Rng;

pub const SESSION_COOKIE_NAME: &str = "persona_sid";

/// Сгенерировать случайный Base64/Hex `nonce` для CSP на каждый HTTP-запрос.
pub fn generate_csp_nonce() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Сформировать строгую политику `Content-Security-Policy` без внешних CDN.
pub fn build_csp_header(nonce: &str) -> String {
    format!(
        "default-src 'self'; \
         script-src 'self' 'nonce-{nonce}'; \
         style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; \
         connect-src 'self' ws: wss:; \
         font-src 'self'; \
         object-src 'none'; \
         base-uri 'self'; \
         frame-ancestors 'none'; \
         form-action 'self'"
    )
}

/// Набор стандартных заголовков безопасности для каждого HTTP-ответа.
pub fn security_headers(nonce: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Content-Security-Policy", build_csp_header(nonce)),
        ("X-Frame-Options", "DENY".to_string()),
        ("X-Content-Type-Options", "nosniff".to_string()),
        ("Referrer-Policy", "no-referrer".to_string()),
        (
            "Permissions-Policy",
            "camera=(), microphone=(), geolocation=(), payment=()".to_string(),
        ),
    ]
}

/// Сформировать строку `Set-Cookie` с флагами `HttpOnly; SameSite=Strict; Path=/`.
pub fn format_session_cookie(raw_token: &str, max_age_secs: i64, secure: bool) -> String {
    let sec_flag = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE_NAME}={raw_token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_secs}{sec_flag}"
    )
}

/// Извлечь значение сессионной Cookie из заголовка `Cookie`.
pub fn extract_session_cookie(cookie_header: Option<&str>) -> Option<String> {
    let header = cookie_header?;
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == SESSION_COOKIE_NAME
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cookie_and_builds_csp() {
        let header = "theme=dark; persona_sid=abcdef123456; other=1";
        assert_eq!(
            extract_session_cookie(Some(header)).as_deref(),
            Some("abcdef123456")
        );
        let nonce = generate_csp_nonce();
        let csp = build_csp_header(&nonce);
        assert!(csp.contains(&format!("'nonce-{nonce}'")));
        assert!(csp.contains("frame-ancestors 'none'"));
    }
}
