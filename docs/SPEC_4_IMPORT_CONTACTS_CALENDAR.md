# Техспека №4: Импорт истории Telegram, карточки контактов (vCard) и проактивный календарь (iCalendar)

## 0. Инварианты проекта
- Rust `edition = "2024"`, лицензия `AGPL-3.0-or-later`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде.
- Внешние адреса задаются раздельно через `host`, `port` и `endpoint`.
- Согласно `AGENTS.md`, модели персонажа (`WaifuGemma4`) **не передаются** описания инструментов (`tools` / `MCP`); извлечение событий и обновление карточек выполняется через детерминированные и фоновые задачи `persona-core`, а ручное управление — через HTTP API `persona-web` и CLI-команды.
- Все экспортируемые файлы (`.vcf`, `.ics`) генерируются строго по стандартам RFC 6350 (vCard 4.0) и RFC 5545 (iCalendar 2.0).

---

## Часть 1. Миграция базы данных (`migrations/0003_contacts_and_calendar.sql`)

- **Таблица `contact_cards` (привязана к `persons.id`):**
  - `person_id TEXT PRIMARY KEY NOT NULL REFERENCES persons(id) ON DELETE CASCADE`
  - `full_name TEXT`
  - `telegram_username TEXT`
  - `phone TEXT`
  - `email TEXT`
  - `city TEXT`
  - `timezone TEXT NOT NULL DEFAULT 'Asia/Yekaterinburg'`
  - `interests_json TEXT NOT NULL DEFAULT '[]'`
  - `notes TEXT`
  - `updated_at TEXT NOT NULL`
- **Таблица `calendar_events`:**
  - `id TEXT PRIMARY KEY NOT NULL` (UUIDv7)
  - `person_id TEXT REFERENCES persons(id) ON DELETE CASCADE` (`NULL` — личное напоминание владельца)
  - `title TEXT NOT NULL`
  - `description TEXT`
  - `event_type TEXT NOT NULL CHECK (event_type IN ('followup_ping', 'shared_meeting', 'owner_reminder'))`
  - `trigger_at INTEGER NOT NULL` (Unix timestamp срабатывания)
  - `status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'triggered', 'cancelled', 'skipped'))`
  - `context_hint TEXT`
  - `created_at TEXT NOT NULL`
- Индекс `idx_calendar_events_pending ON calendar_events(trigger_at) WHERE status = 'pending'`.

---

## Часть 2. Конвейер импорта `TG JSON / JSONL` (`crates/persona-core/src/tg_importer.rs`)

### 2.1. Парсер экспорта Telegram и CLI-команда в `persona-web`
- Поддержка формата Telegram Desktop (`result.json` с `chats.list` / одиночным объектом чата -> `messages`) и построчного `.jsonl`.
- Привязка собеседника через `get_or_create_user(..., ChannelKind::Telegram, ...)` с возможностью задать `InteractionMode` (`active` или `soft_hold` для «чемоданов без ручки»).
- Идемпотентность: повторный импорт того же файла пропускает сообщения, для которых в `messages` уже существует запись с тем же `(channel = 'telegram', user_id, external_msg_id)`.
- CLI-подкоманда `persona-web import-tg --file <path> [--mode active|soft_hold] [--skip-llm-filter]`.

### 2.2. Нейтральная LLM-фильтрация фактов без искажения сути
- Сообщения диалога нарезаются батчами по 25 реплик и прогоняются через `LlmClient` с жёстким системным промптом:
  - извлечь объективные факты, события, интересы, город, имя, договорённости и границы общения;
  - не приукрашивать факты и не переносить резкий/токсичный стиль переписки в манеру ответов Алисы.
- Извлечённые факты обновляют `contact_cards` (через `upsert_contact_card`) и записываются в `memory_items` (`Veracity::Imported`) и `MemoryHub` (`RetainTask`).

---

## Часть 3. Карточки контактов (`.vcf`), календарь (`.ics`) и проактивный планировщик

### 3.1. Генерация RFC-файлов и HTTP API (`crates/persona-core/src/dav_export.rs` + `persona-web`)
- `GET /api/v1/contacts/{person_id}/vcard` -> возвращает `contact.vcf` (`Content-Type: text/vcard; charset=utf-8`, vCard 4.0).
- `GET /api/v1/calendar/{event_id}/ics` -> возвращает `event.ics` (`Content-Type: text/calendar; charset=utf-8`, iCalendar 2.0).
- `POST /api/v1/calendar/events` (защищённый CSRF-токеном) -> создание события/напоминания вручную из веб-интерфейса.

### 3.2. Фоновый детектор событий и проактивные пинги (`crates/persona-tg/src/scheduler.rs`)
- В фоновом цикле после обработки реплик собеседника (`ActorRole::Interlocutor`) детектор намерений/планов (например, *«в выходные бегу полумарафон»*) создаёт `calendar_events` с `event_type = 'followup_ping'` и `trigger_at` после указанного времени.
- **Фоновый тикер в `persona-tg` (интервал 60 секунд):**
  - Выбирает события `status = 'pending'` и `trigger_at <= now`.
  - **Защитные проверки перед отправкой:**
    1. Собеседник не в `InteractionMode::Blocked` и нет активной ручной паузы (`!is_manually_paused`).
    2. Локальное время собеседника (`contact_cards.timezone`, fallback на `cfg.persona.timezone`) попадает в дневное окно `10:00–21:00` (иначе `trigger_at` сдвигается на ближайшие `10:30`).
    3. С последнего сообщения в чате прошло не менее `4` часов (`14400` сек).
  - Генерирует тёплое сообщение по `context_hint` с учётом `InteractionMode` (`active` / `soft_hold`) и правила осознанного молчания `[[NO_REPLY]]`, отправляет через активный контур Telegram (`mtproto` / `bot_api`) и переводит событие в `status = 'triggered'`.

---

## Часть 4. Проверка
- Выполнить `cargo fmt --all -- --check`, `cargo test --workspace` и `cargo clippy --workspace --all-targets -- -D warnings`.
