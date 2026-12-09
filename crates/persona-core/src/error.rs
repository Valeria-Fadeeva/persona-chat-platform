// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Типизированные ошибки ядра `persona-core`.

use thiserror::Error;

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("ошибка конфигурации: {0}")]
    Config(String),

    #[error("ошибка ввода-вывода: {0}")]
    Io(#[from] std::io::Error),

    #[error("ошибка базы данных SQLite: {0}")]
    Database(#[from] sqlx::Error),

    #[error("ошибка состояния SQLite: {0}")]
    Storage(String),

    #[error("ошибка миграции базы данных: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),

    #[error("ошибка HTTP-запроса к локальному сервису: {0}")]
    Http(#[from] reqwest::Error),

    #[error("ошибка сериализации JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("несовпадение размерности вектора: ожидалось {expected}, получено {actual}")]
    DimensionMismatch { expected: usize, actual: usize },

    #[error("ответ модели заблокирован выходным фильтром: {0}")]
    OutputGuardBlocked(String),

    #[error("контекст модели переполнен")]
    ContextOverflow,

    #[error("пользователь заблокирован: {0}")]
    UserBanned(String),

    #[error("ошибка сквозного связывания профилей: {0}")]
    IdentityLink(String),
}
