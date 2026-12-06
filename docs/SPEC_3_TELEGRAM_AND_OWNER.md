# SPEC 3 — Telegram, владелец и режимы диалога

## Инварианты

- Контур — `untrusted_persona`. Модель персонажа фиксирована: `WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf` через `ai-gateway` `127.0.0.1:11440`; `"model": "auto"` запрещён.
- В запрос к LLM **не передаются** `tools`/MCP — ни для собеседника, ни для владельца. Единственное отличие владельца — заголовок `X-Actor-Role: owner` (`interlocutor` для остальных), добавляемый в `crates/persona-core/src/llm_client.rs`.
- Секреты Telegram хранятся только в environment; в `config.toml` записаны лишь имена переменных. Значения читаются `TelegramConfig::resolve_secret` и не попадают в логи.
- Все SQL — параметризованные `sqlx`-запросы; каждая выборка/запись ограничена `person_id` либо `chat_id`, привязанным к `person_id`.
- В продакшен-коде (`crates/*/src/**`) нет `.unwrap()`, `.expect()` и `panic!()`.

## 1. Владелец и роль актора

### 1.1 Конфигурация

```toml
[owner]
canonical_person_id = ""      # пусто = проверка по person_id отключена
telegram_user_id = 0          # 0 = проверка по Telegram user_id отключена

[telegram]
enabled = false
session_db_path = "/var/lib/persona-chat-platform/data/telegram_session.sqlite"
debounce_min_secs = 5
debounce_max_secs = 8
sleep_start_hour = 1
sleep_end_hour = 8
bot_token_env = "TELEGRAM_BOT_TOKEN"
api_id_env = "TELEGRAM_API_ID"
api_hash_env = "TELEGRAM_API_HASH"
phone_env = "TELEGRAM_PHONE"
manual_pause_secs = 300       # 0 отклоняется AppConfig::validate()
```

Оба поля `[owner]` могут быть заданы одновременно: роль `Owner` присваивается, если совпало **любое** из них. Источник — `crates/persona-core/src/config.rs`.

### 1.2 `ActorRole`

`ActorRole` вычисляется в `ChatOrchestrator::process_turn` **после** `resolve_telegram_identity`, чтобы использовался канонический `person_id`:

- `Owner` — `person.id == owner.canonical_person_id` либо (канал `Telegram`) числовой `user.id == owner.telegram_user_id`.
- `Interlocutor` — все остальные, включая веб-трафик.

Роль передаётся в `LlmClient::generate_reply` и затем в `send_completion` как `X-Actor-Role`. Пейлоад запроса не меняется.

### 1.3 Осознанное молчание

`crates/persona-core/src/orchestrator.rs` объявляет `NO_REPLY_TOKEN = "[[NO_REPLY]]"`. Инструкция добавляется в системный промпт **только** для `Interlocutor`; промпт владельца не изменяется.

`TurnResponse` получает поле `should_send: bool`. Значение `false` выставляется только когда роль `Interlocutor` и первый сгенерированный пузырь после `trim()` равен `[[NO_REPLY]]` или начинается с `[[NO_REPLY]]`. При `should_send == false`:

- `bubbles` пуст, `full_reply` пуст;
- сообщения `assistant` в `messages` не создаются;
- задача `retain` в долговременную память не планируется;
- бот не отправляет ни одного сообщения.

Владелец всегда получает ответ: `should_send` для `Owner` равен `true`.

### 1.4 Режимы взаимодействия

`persons.interaction_mode` принимает значения `active`, `manual_pause`, `soft_hold`, `blocked` (`crates/persona-core/src/telegram_state.rs`):

- `active` — обычный диалог.
- `manual_pause` — бот не отвечает, пока `manual_pause_until > now`; входящие сообщения откладываются.
- `soft_hold` — мягкие личные границы без агрессии: для `Interlocutor` дополнительно внедряется короткая инструкция отвечать сдержанно и при закрытой теме использовать `[[NO_REPLY]]`.
- `blocked` — бот ничего не делает, ответ и отложенная отправка не планируются.

## 2. Состояние в базе данных

Миграция `migrations/0002_telegram_and_modes.sql`:

```sql
ALTER TABLE persons
    ADD COLUMN interaction_mode TEXT NOT NULL DEFAULT 'active'
    CHECK (interaction_mode IN ('active', 'manual_pause', 'soft_hold', 'blocked'));
ALTER TABLE persons ADD COLUMN manual_pause_until INTEGER;
ALTER TABLE messages ADD COLUMN owner_override INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS telegram_chats (
    chat_id INTEGER PRIMARY KEY NOT NULL,
    person_id TEXT NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    channel_type TEXT NOT NULL CHECK (channel_type IN ('private', 'group', 'channel')),
    username TEXT,
    last_bot_msg_id INTEGER,
    pending_after_pause INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_telegram_chats_person ON telegram_chats(person_id);
CREATE INDEX IF NOT EXISTS idx_telegram_chats_pending
    ON telegram_chats(pending_after_pause) WHERE pending_after_pause = 1;
```

Типы-обёртки и функции доступа находятся в `crates/persona-core/src/telegram_state.rs`: `InteractionMode`, `get_interaction_mode`, `set_interaction_mode`, `is_manually_paused`, `upsert_telegram_chat`, `set_bot_message_id`, `set_pending_after_pause`, `get_telegram_chat`, `due_pending_chats`.

`NewMessage` (`crates/persona-core/src/db.rs`) содержит `owner_override: bool` и `tokens_out: Option<i64>`; `insert_message` связывает реплику с `person_id` и `user_id`.

## 3. Два контура `persona-tg`

`crates/persona-tg` — единый бинарник с двумя внутренними циклами (`tokio::join!`): Bot API и MTProto Userbot. Внешних фоновых сервисов нет; каждый контур имеет собственный внутренний `tokio::time::interval` на 15 секунд для отложенных сообщений.

### 3.1 Bot API (`crates/persona-tg/src/bot_api.rs`)

- Токен берётся из `bot_token_env`, long polling через `getUpdates` (`teloxide`), offset увеличивается по `update.id`.
- Для каждого входящего сообщения:
  1. `incoming_text` снимает префикс `/start`: из `/start TG-XXXX-XXXX` остаётся `TG-XXXX-XXXX`; остальной текст передаётся в `orchestrator.process_turn` без изменений. `identity_linker` распознаёт код, проверяет TTL и привязывает Telegram-аккаунт к канонической личности.
  2. Текст проходит `inspect_user_input` до попадания в LLM.
  3. Внутри sleep-окна (`sleep_start_hour`..`sleep_end_hour`) ответ не генерируется.
  4. Если чат в `manual_pause`, сообщение кладётся в `PendingPayloads` (память, ключ — `chat_id`) и в БД выставляется `pending_after_pause = 1`.
  5. Иначе сообщение уходит в дебаунсер `TgDebouncer` (ключ — `(chat_id, tg_user_id)`), после чего вызывается генерация и отправка пузырей.
- Перед отправкой показывается `typing`; ошибки `FLOOD_WAIT` обрабатываются через `AsResponseParameters::retry_after()` с повтором.
- После успешной отправки `set_bot_message_id` сохраняет `last_bot_msg_id`. `note_sent_reply` выставляет `manual_pause` на `manual_pause_secs` **только** если отправлен хотя бы один пузырь и роль — `Interlocutor`. Ответы владельцу и осознанное молчание паузу не создают.
- Тикер раз в 15 секунд вызывает `dispatch_due`: `due_pending_chats` выбирает чаты, у которых `manual_pause_until` истёк; отложенное сообщение возвращается в дебаунсер и отправляется обычным путём.

### 3.2 MTProto Userbot (`crates/persona-tg/src/mtproto.rs`)

- `api_id`, `api_hash`, `phone` читаются по именам env-переменных; сессия `grammers-session` хранится в `SqliteSession` по `session_db_path`. Поддерживается `bot_sign_in`, иначе — интерактивный ввод кода.
- `SenderPool` + `Client` потоково получают обновления; `PeerRef` кэшируются в `PeerRefs` по `chat_id` для отложенной отправки.
- Входящие сообщения проходят тот же путь, что и в Bot API: проверка паузы → дебаунсер → `generate_telegram_reply` → typing → `send_text` → `note_sent_reply`. `FLOOD_WAIT` разбирается из `InvocationError::Rpc` (`err.name == "FLOOD_WAIT"`, `err.value`).
- Исходящие сообщения:
  - `msg_id`, отправленные этим Userbot, попадают в `SentMsgIds` и при получении обновления пропускаются — они не считаются «перехватом» владельца.
  - Остальные исходящие сообщения обрабатываются `ChatOrchestrator::record_owner_override`: текст сохраняется в `messages` с `owner_override = true`, планируется фоновый `retain`, а для `person_id` владельца выставляется `manual_pause` на `manual_pause_secs`.
  - Запись в memory и пауза создаются только при `ActorRole::Owner` и `trust_score >= 70`; `record_owner_override` возвращает `Some(person_id)` или `None`.
  - Чат привязывается к владельцу через `upsert_telegram_chat`, поэтому последующие входящие сообщения попадают в отложенную очередь до окончания паузы.

### 3.3 Общая отправка (`crates/persona-tg/src/main.rs`)

`generate_telegram_reply` проверяет sleep-окно, `blocked`, `inspect_user_input`, задержку гуманизации, затем вызывает `process_turn` с `IncomingTurn` и возвращает `(person_id, bubbles)` с учётом `should_send`. `deliver_reply` отправляет пузыри через переданный замыкающийся адаптер и после этого вызывает `note_sent_reply`. Если `person_id` пуст (ранний отказ до генерации), `note_sent_reply` не вызывается.

`TgChatType` (`Private`, `Group`, `Channel`) используется и в Bot API, и в MTProto; `as_str()` возвращает значения, допустимые CHECK-ограничением `telegram_chats.channel_type`.

## 4. Проверки

Команды, которые должны проходить в репозитории:

```bash
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Unit-тесты покрывают: нейтрализацию управляющих токенов, Base64-обфускацию, обрыв незакрытого `<|channel>thought`, утечку системного промпта, фильтрацию по `person_id`, роль владельца по `person_id`/`telegram_user_id`, границы `[[NO_REPLY]]`, roundtrip `InteractionMode` и изоляцию паузы/отложенного флага по чату.
