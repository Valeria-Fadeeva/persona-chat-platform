# SPEC 4 — Импорт контактов и календарь (vCard/iCalendar)

## 1. Цель

- Импортировать историю переписки Telegram в SQLite/Hindsight с сохранением `person_id`, дедупликацией и режимом взаимодействия.
- Экспортировать карточки контактов в vCard 4.0 (`render_vcard`) и события в iCalendar 2.0 (`render_ics`).
- Планировать проактивные напоминания и отправлять их через активный Telegram-контур.

## 2. Миграции

- `migrations/0003_contacts_and_calendar.sql`:
  - `contact_cards` — карточки контактов с `person_id`, `full_name`, `telegram_username`, `phone`, `email`, `city`, `timezone`, `interests_json`, `notes`, `updated_at`.
  - `calendar_events` — события с `id`, `person_id` (может быть `NULL` для личного напоминания владельца), `title`, `description`, `event_type`, `trigger_at`, `status`, `context_hint`, `created_at`.
  - Индексы по `trigger_at` для ожидающих событий и по `person_id`.
- `event_type`: `followup_ping`, `shared_meeting`, `owner_reminder`; `status`: `pending`, `triggered`, `cancelled`, `skipped`.
- Все запросы — параметризованный `sqlx`; изоляция по `person_id` обязательна.

## 3. Импорт истории Telegram (`persona-core`)

- `tg_importer.rs::import_telegram_history_file(pool, cfg, llm, memory, file, mode)` читает экспорт Telegram (`result.json` или `.jsonl`).
- Каждое сообщение привязывается к `person_id` владельца из `cfg.owner.telegram_user_id`; ключ дедупликации — `(channel = 'telegram', user_id, external_msg_id)`.
- Сообщения владельца сохраняются с `role = 'assistant'` и `owner_override = true`; остальные — как реплики собеседника.
- С извлечением фактов: `LlmClient::generate_summary_text` → `[[FACTS]]` → `weibull::Veracity::Imported` и запись в `MemoryHub` только при `trust_score >= 70`.
- `--skip-llm-filter` передаёт `llm = None, memory = None`: импортируются только сообщения, без извлечения фактов.
- Итоговый режим пишется через `set_interaction_mode(person_id, mode, Some(now_ts))`.

## 4. Экспорт vCard и iCalendar

### 4.1 HTTP API (`persona-web`)

| Метод | Путь | Ответ |
| --- | --- | --- |
| `GET` | `/api/v1/contacts/{person_id}/vcard` | `text/vcard; charset=utf-8`, `contact.vcf` |
| `GET` | `/api/v1/calendar/{event_id}/ics` | `text/calendar; charset=utf-8`, `event.ics` |
| `POST` | `/api/v1/calendar/events` | `201 Created`, JSON созданного события |

- `handlers::contact_vcard`: требуется сессия; путь должен совпадать с `sess.person_id`, иначе `403`. Карточка собирается через `get_or_build_contact_card`.
- `handlers::calendar_event_ics`: требуется сессия; событие с `person_id = NULL` доступно владельцу, событие с конкретным `person_id` — только его владельцу. Отсутствующее событие — `404`.
- `handlers::create_event`: проверяются `Origin` (`check_origin`), сессия и CSRF (`x-csrf-token`, `verify_csrf_token`). Поле `person_id` в теле запроса, если задано, обязано совпадать с `sess.person_id`; `null` создаёт личное напоминание владельца. Пустой `title` — `400`.
- Тело `POST`: `person_id`, `title`, `description`, `event_type`, `trigger_at` (Unix-секунды), `context_hint`.

### 4.2 CLI импорта

```bash
persona-web import-tg --file <path> [--mode active|soft_hold] [--skip-llm-filter]
```

- `--mode` разбирается через `InteractionMode::parse` и ограничен значениями `active` (по умолчанию) и `soft_hold`.
- `--skip-llm-filter` отключает вызов LLM и запись в Hindsight.
- Команда открывает тот же `AppConfig` и пул SQLite, что и `serve`, и печатает итоговую статистику импорта.

### 4.3 Проактивный планировщик (`persona-tg`)

- `scheduler.rs::collect_due_proactive_messages(cfg, orchestrator)` выбирает до 10 событий `pending` с `trigger_at <= now`.
- Проверки перед отправкой: режим из `telegram_chats`, `manual_pause_until`, тихие часы (10:00–21:00 по часовому поясу собеседника), минимальная тишина 4 часа после последнего сообщения.
- Текст генерируется через `LlmClient::generate_summary_text` без инструментов/MCP; `[[NO_REPLY]]` означает `skipped`.
- Перед возвратом сообщение пишется в SQLite как реплика `assistant`, а событие получает статус `triggered`.
- Планировщик вызывается из `bot_api.rs` и `mtproto.rs` отдельным тикером раз в 60 с; существующий тикер 15 с для `dispatch_due` сохраняется. Общий `ProactiveLock` сериализует сбор событий между контурами, чтобы не отправить одно напоминание дважды.
- Возвращённые пары `(chat_id, text)` отправляются через контур, в котором сработал тикер: Bot API — `send_text(bot, ChatId, ...)`; MTProto — `send_text(client, PeerRef, ...)`, `PeerRef` берётся из кэша диалогов или находится через `iter_dialogs()`.
- Внешние фоновые сервисы не используются.

Автоматического детектора событий по завершённым репликам пока нет: события создаются через `POST /api/v1/calendar/events` и в unit-тестах `dav_export.rs`.

## 5. Проверки

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
