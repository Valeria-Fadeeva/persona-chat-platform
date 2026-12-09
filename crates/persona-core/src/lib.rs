// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! `persona-core` — общее ядро диалоговой платформы (`Web` и `Telegram`):
//! конфигурация, SQLite WAL + экспорт JSONL, типизированная память (Вейбулл,
//! шкала доверия, битемпоральность), сквозная идентификация (`Web <-> Telegram`),
//! детектор пола, кэш времени, гибридный LLM-клиент (`ai-gateway`), Output Guard
//! и клиенты `Hindsight` / `BGE-large` / `Qdrant`.

pub mod config;
pub mod dav_export;
pub mod db;
pub mod error;
pub mod export;
pub mod gender_detector;
pub mod identity_linker;
pub mod llm_client;
pub mod memory_clients;
pub mod orchestrator;
pub mod output_guard;
pub mod telegram_state;
mod text;
pub mod tg_importer;
pub mod tg_queue;
pub mod time_context;
pub mod weibull;
