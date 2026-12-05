# Техспека: Идентификация владельца (`Owner_ID`) и интеграция Telegram в `persona-chat-platform`

## 0. Инварианты проекта
- Rust `edition = "2024"`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде.
- Внешние адреса задаются раздельно через `host`, `port` и `endpoint`.
- Секреты (токены ботов, API-ключи, `api_hash`) передаются строго через переменные окружения (`*_env`).

---

## Часть 1. Идентификация владельца (`Owner_ID`) и разграничение прав (`persona-core`)

### 1.1. Конфигурация (`crates/persona-core/src/config.rs`)
- Добавить секцию `OwnerConfig` в `AppConfig`:
  ```toml
  [owner]
  canonical_person_id = "..."
  telegram_user_id = 0
  ```
- При старте или привязке Telegram через Deep Link автоматически связывать `telegram_user_id` с `canonical_person_id`.

### 1.2. Ролевая модель и осознанное молчание (`crates/persona-core/src/orchestrator.rs`)
- Ввести перечисление `ActorRole { Owner, Interlocutor }`:
  - Если `person_id == config.owner.canonical_person_id` -> `ActorRole::Owner`.
  - Иначе -> `ActorRole::Interlocutor`.
- **Разделение возможностей и промптов:**
  - Для `ActorRole::Owner`: подключается системный промпт личного ассистента и передаётся список инструментов (`tools` / `MCP`), в заголовки запроса к LLM добавляется `X-Actor-Role: owner`.
  - Для `ActorRole::Interlocutor`: массив `tools` в запрос к LLM **не передаётся** (полный запрет вызова инструментов на уровне ядра), применяется режим общения собеседника (`active` или `soft_hold` — мягкие личные границы без агрессии), заголовок `X-Actor-Role: interlocutor`.
- **Механизм осознанного молчания (`[[NO_REPLY]]`):**
  - В системный промпт для `ActorRole::Interlocutor` вшивается инструкция: если диалог логически закрыт (например, после прощания пришёл короткий ответ «спасибо», «хорошо», «и тебе», эмодзи без вопроса или продолжения темы), модель обязана вернуть строго токен `[[NO_REPLY]]` без лишнего текста.
  - В `TurnOutput` добавляется поле `should_send: bool`. Если ответ модели после `trim()` равен `[[NO_REPLY]]` (или начинается с `[[NO_REPLY]]`), `should_send = false` — канал доставки (Telegram / Web UI) не отправляет сообщение собеседнику.


---

## Часть 2. Миграция базы данных (`migrations/0002_telegram_and_modes.sql`)
- Добавить в таблицу `persons`:
  - `interaction_mode TEXT NOT NULL DEFAULT 'active'` (`active` | `soft_hold` | `blocked`)
  - `manual_pause_until INTEGER` (Unix timestamp окончания автопаузы при перехвате диалога владельцем)
- Создать таблицу `telegram_chats`:
  - `chat_id INTEGER PRIMARY KEY`, `person_id TEXT NOT NULL`, `channel_type TEXT NOT NULL` (`bot_api` | `userbot`), `username TEXT`, `last_bot_msg_id INTEGER`, `updated_at INTEGER NOT NULL`.

---

## Часть 3. Двухконтурный сервис Telegram (`crates/persona-tg`)

### 3.1. Контур 1: Bot API (публичный бот и Deep Link авторизация)
- Поддержка команды `/start link_<token>`: проверяет одноразовый токен из `identity_links` (сгенерированный в веб-профиле Алисы), связывает `telegram_user_id` с `person_id` и переносит историю.
- Обычные сообщения в бота маршрутизируются через `orchestrator.process_turn(...)`.

### 3.2. Контур 2: Userbot (MTProto) с бесшовным перехватом и отложенной реакцией (Human-in-the-Loop)
- В `config.toml` добавить настройку `[telegram] manual_pause_secs = 300` (5 минут по-умолчанию, настраивается в конфиге).
- Отслеживание всех сообщений в личных диалогах (`incoming` и `outgoing`):
  - **Если сообщение исходящее (`out == true`) и его `msg_id` отсутствует в кэше отправленных самим ботом:**
    1. Считается, что в диалог вступила сама владелица (с телефона или десктопа).
    2. В `persons.manual_pause_until` выставляется пауза на `manual_pause_secs` (`300` секунд).
    3. Текст сообщения владелицы всё равно сохраняется в `messages` (с меткой `owner_override`) и отправляется в фоновую экстракцию памяти (`Hindsight`), чтобы Алиса знала контекст.
  - **Если сообщение входящее (`out == false`):**
    1. Реплика всегда сохраняется в `messages` (`role = user`).
    2. Если `interaction_mode == 'blocked'` — бот ничего не делает.
    3. Если `now < manual_pause_until` — сообщение помечается как ожидающее (`pending_after_pause = true` в `telegram_chats`), мгновенный ответ не генерируется.
    4. Если `now >= manual_pause_until` — вызывается `orchestrator.process_turn(...)` с учётом `interaction_mode` (`active` или `soft_hold`) и анализа последних реплик: если `TurnOutput.should_send == true`, отправляется ответ с имитацией `typing` и сохранением `msg_id`; если `[[NO_REPLY]]` — бот сохраняет тишину.
- **Фоновый проверщик истёкших пауз (тикер раз в 15 секунд в `persona-tg`):**
  - Выбирает чаты, где `pending_after_pause == true` и `now >= persons.manual_pause_until` (то есть 5 минут вышли, а владелица так и не ответила на последнее входящее сообщение).
  - Сбрасывает `pending_after_pause = false`, загружает контекст переписки и режим собеседника (`active` или `soft_hold`) и запускает `orchestrator.process_turn(...)` с пометкой, что пауза владельца истекла:
    - Если модель решает, что тема требует ответа (особенно в режиме `active` или при прямом вопросе) -> отправляет мягкий ответ от имени Алисы (`TurnOutput.should_send == true`).
    - Если переписка уже исчерпана или это `soft_hold` на пустую реплику -> модель возвращает `[[NO_REPLY]]`, и бот не тревожит собеседника.
- Соблюдение пауз и обработка `FLOOD_WAIT` при отправке сообщений.

---

## Часть 4. Проверка
- Выполнить `cargo fmt --all -- --check`, `cargo test --workspace` и `cargo clippy --workspace --all-targets -- -D warnings`.
