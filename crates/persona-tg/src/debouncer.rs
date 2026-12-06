// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Буферизатор (Debouncer) входящих сообщений в Telegram:
//! объединяет серию коротких сообщений от одного собеседника за 5–8 секунд
//! в один контекстный ход перед обращением в `ChatOrchestrator`.

#![allow(dead_code)]
use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, Utc};
use rand::RngExt;
use tokio::{sync::Mutex, time::sleep};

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

struct UserBuffer {
    generation: u64,
    items: Vec<PendingTgMessage>,
}

pub struct TgDebouncer {
    buffers: Mutex<HashMap<(i64, String), UserBuffer>>,
    min_delay: Duration,
    max_delay: Duration,
}

impl TgDebouncer {
    pub fn new(min_secs: u64, max_secs: u64) -> Self {
        let lo = min_secs.max(1);
        let hi = max_secs.max(lo);
        Self {
            buffers: Mutex::new(HashMap::new()),
            min_delay: Duration::from_secs(lo),
            max_delay: Duration::from_secs(hi),
        }
    }

    fn random_window(&self) -> Duration {
        let mut rng = rand::rng();
        let ms = rng.random_range(self.min_delay.as_millis()..=self.max_delay.as_millis());
        Duration::from_millis(ms as u64)
    }

    /// Добавить сообщение в буфер и дождаться тишины. Возвращает `Some(batch)`,
    /// только если за время ожидания не пришло новых сообщений от этого пользователя.
    pub async fn push_and_wait(&self, msg: PendingTgMessage) -> Option<MergedTgBatch> {
        let user_key = (msg.chat_id, msg.tg_user_id.clone());
        let current_gen = {
            let mut map = self.buffers.lock().await;
            let entry = map.entry(user_key.clone()).or_insert_with(|| UserBuffer {
                generation: 0,
                items: Vec::new(),
            });
            entry.generation += 1;
            entry.items.push(msg);
            entry.generation
        };

        sleep(self.random_window()).await;

        let mut map = self.buffers.lock().await;
        let entry = map.get(&user_key)?;
        if entry.generation != current_gen {
            // Пришло более свежее сообщение — этот таск уступает место последнему.
            return None;
        }

        let finished = map.remove(&user_key)?;
        let first = finished.items.first()?.clone();
        let last = finished.items.last()?.clone();
        let reply_to = finished.items.iter().find_map(|m| m.reply_to_external_id);
        let combined_text = finished
            .items
            .iter()
            .map(|m| m.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");

        Some(MergedTgBatch {
            tg_user_id: first.tg_user_id,
            tg_username: last.tg_username.or(first.tg_username),
            display_name: last.display_name.or(first.display_name),
            chat_id: first.chat_id,
            channel_type: first.channel_type,
            last_external_msg_id: last.external_msg_id,
            reply_to_external_id: reply_to,
            combined_text,
            timestamp: last.received_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn merges_rapid_messages_from_same_user() {
        let deb = Arc::new(TgDebouncer::new(1, 1));
        let d1 = Arc::clone(&deb);
        let d2 = Arc::clone(&deb);

        let t1 = tokio::spawn(async move {
            d1.push_and_wait(PendingTgMessage {
                tg_user_id: "1001".into(),
                chat_id: -100500,
                channel_type: TgChatType::Private,
                tg_username: Some("alex".into()),
                display_name: Some("Alex".into()),
                external_msg_id: 10,
                reply_to_external_id: None,
                text: "Привет".into(),
                received_at: Utc::now(),
            })
            .await
        });

        tokio::time::sleep(Duration::from_millis(150)).await;
        let t2 = tokio::spawn(async move {
            d2.push_and_wait(PendingTgMessage {
                tg_user_id: "1001".into(),
                chat_id: -100500,
                channel_type: TgChatType::Private,
                tg_username: Some("alex".into()),
                display_name: Some("Alex".into()),
                external_msg_id: 11,
                reply_to_external_id: None,
                text: "Как дела?".into(),
                received_at: Utc::now(),
            })
            .await
        });

        let r1 = t1.await.unwrap();
        let r2 = t2.await.unwrap();
        assert!(r1.is_none());
        let batch = r2.expect("второй таск должен забрать объединённую пачку");
        assert_eq!(batch.combined_text, "Привет\nКак дела?");
    }
}
