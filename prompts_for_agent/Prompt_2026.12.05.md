Выполни реализацию из docs/SPEC_TELEGRAM_AND_OWNER.md пошагово в одном потоке (без запуска фоновых задач мониторинга):
1. Добавь OwnerConfig, ActorRole (Owner / Interlocutor) и маркер осознанного молчания [[NO_REPLY]] в crates/persona-core/.
2. Создай миграцию migrations/0002_telegram_and_modes.sql (interaction_mode, manual_pause_until, pending_after_pause, telegram_chats).
3. Реализуй двухконтурный crates/persona-tg (Bot API с /start link_<token> и MTProto Userbot с автоперехватом исходящих сообщений владельца на manual_pause_secs = 300 и тикером проверки истёкших пауз).
4. Прогони cargo fmt --all -- --check, cargo test --workspace и cargo clippy --workspace --all-targets -- -D warnings.

Ответы на уточнения по SPEC_3_TELEGRAM_AND_OWNER.md:
1. Сначала сделай checkpoint-коммит только актуальных изменений документации и кода через `xd://eval/commit` (сохраняя правила из AGENTS.md).
2. По контуру безопасности AGENTS.md: `persona-chat-platform` остаётся строго в контуре `untrusted_persona` с моделью персонажа (`WaifuGemma4`). Передавать `tools / MCP` в LLM ЗАПРЕЩЕНО даже для `Owner`. `Owner` определяется по `[owner] canonical_person_id` и `telegram_user_id` и получает режим диалога `ActorRole::Owner` (без ограничений `soft_hold` и без паузы от самого себя).
3. По типам в `orchestrator.rs`: используем существующий `TurnResponse`, добавив туда `pub should_send: bool`. Если ответ модели после `trim()` равен или начинается с `[[NO_REPLY]]` (только для `ActorRole::Interlocutor`), `should_send = false`, пустые баблы не создаются и ответ ассистента в БД не записывается.
4. По `crates/persona-tg`:
   - Все крейты добавлять только через `cargo add` (`teloxide` для Bot API, `grammers-client` + `grammers-session` для MTProto Userbot).
   - В `TelegramConfig` хранить только имена env-переменных (`bot_token_env`, `api_id_env`, `api_hash_env`, `phone_env`) и `manual_pause_secs = 300`.
   - Deep Link и коды `TG-XXXX-XXXX` уже реализованы в `identity_linker.rs` (`create_web_invite_code` / `resolve_telegram_identity`) и `POST /api/v1/tg-link` — в `persona-tg` нужно поддержать `/start TG-XXXX-XXXX` (срезая префикс `/start `) и передавать текст в `orchestrator.process_turn(...)`.
5. Убери в `AGENTS.md` требование переносить `melawy-doc-indexer` из раздела 1 (индексатор уже вынесен в соседний проект).
