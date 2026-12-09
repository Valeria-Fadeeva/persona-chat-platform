// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Общие типы входящих Telegram-сообщений и объединённой пачки.
//!
//! SPEC_9: само RAM-дебаунсирование заменено SQLite-очередью (`tg_message_queue`),
//! здесь остаются только структуры данных, используемые контурами и очередью.

use chrono::{DateTime, Utc};

/// Тип чата Telegram, совместимый с `telegram_chats.channel_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TgChatType {
    Private,
    Group,
    Channel,
}

impl TgChatType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Group => "group",
            Self::Channel => "channel",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingTgMessage {
    pub tg_user_id: String,
    pub chat_id: i64,
    pub channel_type: TgChatType,
    pub tg_username: Option<String>,
    pub display_name: Option<String>,
    pub external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub text: String,
    pub received_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct MergedTgBatch {
    pub tg_user_id: String,
    pub tg_username: Option<String>,
    pub chat_id: i64,
    pub channel_type: TgChatType,
    pub display_name: Option<String>,
    pub last_external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub combined_text: String,
    pub timestamp: DateTime<Utc>,
}
