// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Бинарник `persona-web`: HTTP/WebSocket веб-сервер (Axum) + CLI-экспорт ChatML JSONL.

mod handlers;
mod state;
mod ws;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, post, put},
};
use clap::{Parser, Subcommand};
use persona_core::{
    config::AppConfig, db::init_sqlite_pool, export::export_chatml_jsonl,
    orchestrator::ChatOrchestrator, telegram_state::InteractionMode,
    tg_importer::import_telegram_history_file,
};
use persona_security::rate_limit::SecurityGate;
use rand::Rng;
use tracing::info;
use uuid::Uuid;

use crate::state::WebState;

#[derive(Parser, Debug)]
#[command(
    name = "persona-web",
    about = "Веб-платформа диалогового AI-компаньона"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Запустить HTTP/WebSocket сервер
    Serve,
    /// Импортировать экспорт истории Telegram (result.json / .jsonl)
    ImportTg {
        #[arg(short, long)]
        file: PathBuf,
        #[arg(long, default_value = "active")]
        mode: String,
        #[arg(long)]
        skip_llm_filter: bool,
    },
    /// Экспортировать чистые диалоги в формат ChatML JSONL
    ExportJsonl {
        #[arg(short, long, default_value = "./exports/chat_dataset.jsonl")]
        output: PathBuf,
        #[arg(long, default_value_t = true)]
        only_clean: bool,
        #[arg(long, default_value_t = 4)]
        min_turns: usize,
    },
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
    let pool = init_sqlite_pool(Path::new(&cfg.server.database_path))
        .await
        .context("ошибка инициализации SQLite WAL")?;
    let orchestrator = ChatOrchestrator::new(cfg.clone(), pool.clone())
        .context("ошибка инициализации ChatOrchestrator")?;

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::ExportJsonl {
            output,
            only_clean,
            min_turns,
        } => {
            let sys_prompt = orchestrator
                .load_system_prompt_template()
                .context("не прочитан системный промпт")?;
            let count = export_chatml_jsonl(&pool, &output, &sys_prompt, only_clean, min_turns)
                .await
                .context("ошибка экспорта JSONL")?;
            println!("Экспортировано сессий: {count} -> {}", output.display());
            return Ok(());
        }
        Commands::ImportTg {
            file,
            mode,
            skip_llm_filter,
        } => {
            let mode = InteractionMode::parse(&mode)
                .filter(|m| matches!(m, InteractionMode::Active | InteractionMode::SoftHold))
                .context("режим должен быть active или soft_hold")?;
            let (llm, memory) = if skip_llm_filter {
                (None, None)
            } else {
                (Some(orchestrator.llm.as_ref()), Some(&orchestrator.memory))
            };
            let stats = import_telegram_history_file(&pool, &cfg, llm, memory, &file, mode)
                .await
                .context("ошибка импорта истории Telegram")?;
            println!(
                "Импорт завершён: person_id={}, импортировано={}, дубликатов={}, фактов={}",
                stats.person_id,
                stats.imported_messages,
                stats.skipped_duplicates,
                stats.extracted_facts
            );
            return Ok(());
        }
        Commands::Serve => {}
    }

    orchestrator.memory.init_storage().await;

    let mut secret = vec![0u8; 32];
    rand::rng().fill_bytes(&mut secret);
    let security = SecurityGate::new(
        cfg.security.rate_limit_per_ip_per_min,
        cfg.security.rate_limit_per_session_per_min,
        cfg.llm.max_concurrent_slots,
        secret,
    );

    let max_body = cfg.server.max_body_bytes;
    let bind_host = cfg.server.bind_host.clone();
    let bind_port = cfg.server.bind_port;

    let dav_feed_token = std::env::var("DAV_FEED_TOKEN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| Uuid::now_v7().to_string());
    let state = Arc::new(WebState {
        cfg: Arc::new(cfg),
        pool,
        orchestrator,
        security,
        dav_feed_token,
    });

    let app = Router::new()
        .route("/", get(handlers::index_page))
        .route("/favicon.ico", get(handlers::favicon))
        .route("/assets/{*path}", get(handlers::static_asset))
        .route("/admin", get(handlers::admin_page))
        .route("/admin.css", get(handlers::admin_css))
        .route("/admin.js", get(handlers::admin_script))
        .route("/api/v1/me", get(handlers::me))
        .route(
            "/dav/{token}/calendar.ics",
            get(handlers::dav_calendar_feed),
        )
        .route(
            "/dav/{token}/contacts.vcf",
            get(handlers::dav_contacts_feed),
        )
        .route("/api/v1/admin/contacts", get(handlers::admin_contacts))
        .route(
            "/api/v1/admin/contacts/{person_id}",
            put(handlers::admin_update_contact),
        )
        .route(
            "/api/v1/admin/import-tg",
            post(handlers::admin_import_tg).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route("/api/v1/admin/calendar", get(handlers::admin_calendar))
        .route(
            "/api/v1/admin/calendar/{event_id}",
            delete(handlers::admin_cancel_event),
        )
        .route(
            "/api/v1/admin/wheel",
            get(handlers::admin_list_wheel).post(handlers::admin_create_wheel),
        )
        .route(
            "/api/v1/admin/wheel/{id}",
            put(handlers::admin_update_wheel).delete(handlers::admin_delete_wheel),
        )
        .route(
            "/api/v1/admin/tasks",
            get(handlers::admin_list_tasks).post(handlers::admin_create_task),
        )
        .route(
            "/api/v1/admin/tasks/{id}",
            put(handlers::admin_update_task).delete(handlers::admin_delete_task),
        )
        .route("/api/v1/admin/tg-queue", get(handlers::admin_tg_queue))
        .route(
            "/api/v1/admin/tg-queue/{chat_id}/flush",
            post(handlers::admin_flush_tg_queue),
        )
        .route(
            "/api/v1/session/challenge",
            post(handlers::session_challenge),
        )
        .route("/api/v1/session/init", post(handlers::session_init))
        .route("/api/v1/history", get(handlers::get_history))
        .route("/api/v1/tg-link", post(handlers::create_tg_link))
        .route(
            "/api/v1/device-link/create",
            post(handlers::create_device_link),
        )
        .route(
            "/api/v1/device-link/claim",
            post(handlers::claim_device_link),
        )
        .route(
            "/api/v1/contacts/{person_id}/vcard",
            get(handlers::contact_vcard),
        )
        .route(
            "/api/v1/calendar/{event_id}/ics",
            get(handlers::calendar_event_ics),
        )
        .route("/api/v1/calendar/events", post(handlers::create_event))
        .route("/ws/chat", get(ws::ws_handler))
        .route("/health", get(handlers::health_check))
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state);

    let addrs = tokio::net::lookup_host((bind_host.as_str(), bind_port))
        .await
        .with_context(|| format!("не разрешить адрес '{bind_host}:{bind_port}'"))?;
    let addr: SocketAddr = addrs
        .into_iter()
        .next()
        .context("пустой DNS-ответ для server.bind_host")?;

    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!("persona-web слушает http://{addr}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
