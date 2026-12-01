// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Типизированные ошибки безопасности (`persona-security`).

use thiserror::Error;

pub type SecResult<T> = Result<T, SecurityError>;

#[derive(Debug, Error)]
pub enum SecurityError {
    #[error("запрос отклонён фильтром безопасности: {0}")]
    Rejected(String),

    #[error("недействительный Proof-of-Work: {0}")]
    InvalidPow(String),

    #[error("ошибка проверки CSRF или Origin: {0}")]
    CsrfViolation(String),

    #[error("сессия недействительна или истекла: {0}")]
    InvalidSession(String),

    #[error("превышен лимит частоты запросов")]
    RateLimited,

    #[error("ошибка базы данных: {0}")]
    Database(#[from] sqlx::Error),
}
