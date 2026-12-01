// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Бинарник `persona-tg-bot`: адаптер Telegram Userbot на базе `grammers`,
//! использующий единый `ChatOrchestrator` и `IdentityLinker` из `persona-core`.

mod debouncer;
mod humanizer;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use chrono::Utc;
use clap::Parser;
use persona_core::{
    config::AppConfig,
    db::{ChannelKind, init_sqlite_pool},
    orchestrator::{ChatOrchestrator, IncomingTurn},
};
use persona_security::input_guard::{GuardVerdict, inspect_user_input};
use tracing::{info, warn};

use crate::{
    debouncer::{MergedTgBatch, TgDebouncer},
    humanizer::{is_sleep_time, read_reaction_delay},
};

#[derive(Parser, Debug)]
#[command(
    name = "persona-tg-bot",
    about = "Telegram Userbot адаптер для persona-chat-platform"
)]
struct Cli {
    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,
}

/// Обработать собранную дебаунсером пачку сообщений из Telegram через `ChatOrchestrator`.
pub async fn process_telegram_batch(
    orchestrator: &ChatOrchestrator,
    batch: MergedTgBatch,
) -> anyhow::Result<Vec<String>> {
    let tz = orchestrator.cfg.persona.parsed_timezone()?;

    if is_sleep_time(
        Utc::now(),
        tz,
        orchestrator.cfg.telegram.sleep_start_hour,
        orchestrator.cfg.telegram.sleep_end_hour,
    ) {
        info!(
            "persona-tg: ночное окно сна ({}..{}), ответ отложен",
            orchestrator.cfg.telegram.sleep_start_hour, orchestrator.cfg.telegram.sleep_end_hour
        );
        return Ok(Vec::new());
    }

    let clean_text = match inspect_user_input(
        &batch.combined_text,
        orchestrator.cfg.server.max_message_chars,
    ) {
        GuardVerdict::Allow { sanitized_text } => sanitized_text,
        GuardVerdict::Reject { reason, .. } => {
            warn!(
                "persona-tg: сообщение от {} отклонено InputGuard ({reason})",
                batch.tg_user_id
            );
            return Ok(Vec::new());
        }
    };

    tokio::time::sleep(read_reaction_delay()).await;

    let turn = IncomingTurn {
        channel: ChannelKind::Telegram,
        external_user_id: batch.tg_user_id,
        tg_username: batch.tg_username,
        display_name: batch.display_name,
        external_msg_id: Some(batch.last_external_msg_id),
        reply_to_message_id: None,
        session_id: None,
        text: clean_text,
        timestamp: batch.timestamp,
        passed_input_guard: true,
    };

    let resp = orchestrator.process_turn(turn).await?;
    let mut sent = Vec::with_capacity(resp.bubbles.len());
    for bubble in resp.bubbles {
        // В живом MTProto-цикле здесь вызывается `client.action(&chat).typing()`
        tokio::time::sleep(bubble.typing_duration).await;
        sent.push(bubble.text);
    }
    Ok(sent)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cfg = AppConfig::load(&cli.config)
        .with_context(|| format!("не удалось загрузить конфиг '{}'", cli.config.display()))?;

    if !cfg.telegram.enabled {
        info!(
            "persona-tg-bot: telegram.enabled = false в config.toml, каркас инициализирован и ожидает включения."
        );
        return Ok(());
    }

    let pool = init_sqlite_pool(Path::new(&cfg.server.database_path))
        .await
        .context("ошибка инициализации SQLite WAL")?;
    let orchestrator = ChatOrchestrator::new(cfg.clone(), pool)
        .context("ошибка инициализации ChatOrchestrator")?;
    orchestrator.memory.init_storage().await;

    let _debouncer = Arc::new(TgDebouncer::new(
        cfg.telegram.debounce_min_secs,
        cfg.telegram.debounce_max_secs,
    ));

    info!(
        "persona-tg-bot готов к подключению MTProto (сессия: {})",
        cfg.telegram.session_db_path
    );
    Ok(())
}
