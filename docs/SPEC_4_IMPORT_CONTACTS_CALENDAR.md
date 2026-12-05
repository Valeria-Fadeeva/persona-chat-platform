# Техспека: Импорт истории Telegram, карточки контактов (vCard) и проактивный календарь (iCalendar)

## 0. Инварианты проекта
- Rust `edition = "2024"`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде.
- Внешние адреса задаются раздельно через `host`, `port` и `endpoint`.
- Все экспортируемые файлы (`.vcf`, `.ics`) генерируются строго по стандартам RFC 6350 (vCard 4.0) и RFC 5545 (iCalendar 2.0).

---

## Часть 1. Миграция базы данных (`migrations/0003_contacts_and_calendar.sql`)

- **Таблица `contact_cards` (привязана к `persons.id`):**
  - `person_id TEXT PRIMARY KEY REFERENCES persons(id)`
  - `full_name TEXT`
  - `telegram_username TEXT`
  - `phone TEXT`
  - `email TEXT`
  - `city TEXT`
  - `timezone TEXT NOT NULL DEFAULT 'Asia/Yekaterinburg'`
  - `interests_json TEXT NOT NULL DEFAULT '[]'` (массив увлечений и тем)
  - `notes TEXT` (нейтральная сводка фактов о собеседнике)
  - `updated_at INTEGER NOT NULL`
- **Таблица `calendar_events`:**
  - `id TEXT PRIMARY KEY`
  - `person_id TEXT` (кому посвящено событие / напоминание; `NULL` — личное событие владельца)
  - `title TEXT NOT NULL`
  - `description TEXT`
  - `event_type TEXT NOT NULL` (`followup_ping` | `shared_meeting` | `owner_reminder`)
  - `trigger_at INTEGER NOT NULL` (Unix timestamp срабатывания)
  - `status TEXT NOT NULL DEFAULT 'pending'` (`pending` | `triggered` | `cancelled` | `skipped`)
  - `context_hint TEXT` (подсказка для LLM, о чём именно тепло поинтересоваться)
  - `created_at INTEGER NOT NULL`

---

## Часть 2. Конвейер импорта `TG JSON / JSONL` (`crates/persona-core/src/tg_importer.rs`)

### 2.1. Парсер экспорта Telegram
- Поддержка стандартного формата Telegram Desktop (`result.json` с массивом `chats.list` -> `messages`) и построчного формата `.jsonl`.
- Привязка диалога по `from_id` (`user<id>`) к существующему или новому `person_id` с возможностью сразу задать режим общения (`active` или `soft_hold` для «чемоданов без ручки»).
- Идемпотентность: повторный импорт того же файла пропускает сообщения с уже сохранённым внешним `tg_message_id`.

### 2.2. Нейтральная LLM-фильтрация фактов без искажения сути
- Сообщения диалога нарезаются окнами по 20–30 реплик и прогоняются через фоновый вызов LLM (`LlmClient`) с жёстким промптом:
  - **Правило 1:** извлечь только объективные факты, события, интересы, договорённости и границы общения (имя, город, хобби, планы).
  - **Правило 2:** не приукрашивать реальность и не копировать резкие или токсичные формулировки в стиль будущих ответов Алисы.
- Извлечённые факты записываются в `contact_cards` (обновляя карточку собеседника) и отправляются в долговременную память (`Hindsight` / `Qdrant`).

---

## Часть 3. Карточки контактов (`.vcf`), календарь (`.ics`) и проактивный планировщик

### 3.1. Экспорт и обмен (`crates/persona-core/src/dav_export.rs` + маршруты `persona-web`)
- `GET /api/v1/contacts/{person_id}/vcard` -> отдаёт готовый файл `contact.vcf` (`Content-Type: text/vcard; charset=utf-8`), совместимый с iCloud, Google Contacts, Thunderbird и Android/iOS.
- `GET /api/v1/calendar/{event_id}/ics` -> отдаёт файл `event.ics` (`Content-Type: text/calendar; charset=utf-8`) для добавления встречи в любой календарь или отправки собеседнику.
- Инструменты (`tools`) для `ActorRole::Owner`: создание/просмотр событий календаря и карточек контактов прямо из диалога с Алисой.

### 3.2. Автоматическое создание триггеров из диалога и проактивные пинги
- В фоновый экстрактор памяти после реплик собеседника добавляется детектор будущих событий (например: *«в выходные бегу полумарафон»*, *«завтра собеседование»*):
  - Автоматически создаётся запись `calendar_events` с `event_type = 'followup_ping'` и `trigger_at` после завершения события.
- **Фоновый планировщик (`crates/persona-tg` / `persona-core`, тикер раз в 5 минут):**
  - Проверяет события `status = 'pending'` и `trigger_at <= now`.
  - **Защитные условия перед отправкой:**
    1. Собеседник не в статусе `blocked` и нет активной ручной паузы (`now >= manual_pause_until`).
    2. Локальное время собеседника (по `contact_cards.timezone`) попадает в тихое дневное окно `10:00–21:00` (если ночь — сдвигает `trigger_at` на `10:30` утра).
    3. С последнего сообщения в чате прошло не менее `4` часов (чтобы не дублировать, если диалог и так идёт прямо сейчас).
  - Генерирует естественное, тёплое сообщение по `context_hint` (с учётом `active` / `soft_hold`), отправляет в Telegram и переводит событие в `status = 'triggered'`.

---

## Часть 4. Проверка
- Выполнить `cargo fmt --all -- --check`, `cargo test --workspace` и `cargo clippy --workspace --all-targets -- -D warnings`.
