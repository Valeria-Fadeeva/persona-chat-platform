# Техспека №9: Событийно-управляемая машина состояний входящих и исходящих сообщений Telegram в SQLite (`tg_message_queue`)

## 0. Контекст и продуктовая логика (Product Requirements)

### 0.1. Проблемы предыдущей реализации (RAM-дебаунсер + `tokio::select!` + `iter_dialogs`)
1. Вызов `updates.next()` внутри `tokio::select!` вместе с периодическими таймерами отменял (`drop`) незавершённый фьючерс чтения обновлений `grammers`, из-за чего живые сообщения не обрабатывались до перезапуска процесса.
2. Попытка опрашивать `client.iter_dialogs()` возвращала закэшированный в локальной `SqliteSession` старый `last_message`, игнорируя свежие входящие сообщения.
3. Хранение входящих батчей и причин ожидания в оперативной памяти (`TgDebouncer` / `PendingPayloads`) терялось при перезапуске и не позволяло прозрачно управлять статусами жизненного цикла сообщения (ожидание, причина задержки, генерация, отправка, подтверждение).

### 0.2. Целевой продуктовый сценарий работы Алисы (5 фаз)
1. **Фаза 1 — Приём в «режиме призрака» (`status = 'pending'`):**
   - Выделенный непрерывный приёмник обновлений (`MTProto` / `Bot API`) получает входящее сообщение **без изменения онлайн-статуса («в сети») и без отметки «прочитано»**.
   - Сообщение немедленно записывается в таблицу `tg_message_queue` в SQLite со статусом `'pending'` и первичной классификацией причины ожидания (`wait_reason`).
2. **Фаза 2 — Оценка контекста и расчёт времени ответа (`respond_after`):**
   - В зависимости от состояния чата и текста определяется категория ожидания (`wait_reason`) и вычисляется метка времени `respond_after` (Unix timestamp):
     - `active_dialog` — активный диалог: короткая пауза дебаунса (`debounce_min_secs..=debounce_max_secs`, по умолчанию 5–8 сек), пока собеседник дописывает соседние реплики; если приходят новые сообщения в этот чат, `respond_after` сдвигается вперёд для всей пачки.
     - `sleep_window` — ночное окно сна (`sleep_start_hour..sleep_end_hour`): `respond_after` переносится на начало утреннего окна + случайный джиттер 5–20 минут.
     - `owner_intervention` — вмешательство владелицы (`ManualPause`): `respond_after = manual_pause_until`; если владелица сама ответила в чате, после истечения паузы выполняется сверка контекста (`catchup_and_reconcile`), и при закрытой теме сообщения переводятся в `status = 'skipped'`.
     - `boundary_cooldown` — токсичность, спам или общение с «чемоданом без ручки» (когда `InputGuard` / `trust_score` фиксирует нарушение границ или навязчивый флуд): увеличенная пауза охлаждения (`boundary_cooldown_secs`, по умолчанию 1800 сек) либо перевод в `status = 'ignored'`.
3. **Фаза 3 — Пробуждение по таймауту (`status = 'pending'` -> `'processing'`):**
   - Как только наступает `now >= respond_after`, фоновый диспетчер переводит все накопившиеся `'pending'`-сообщения данного `chat_id` в статус `'processing'`.
   - **Только в этот момент** для MTProto включается статус **«в сети»** (`UpdateStatus { offline: false }`) и ставятся **две галочки «прочитано»** (`mark_as_read`) — имитируя живого человека, который открыл мессенджер.
4. **Фаза 4 — Генерация ответа и решение о реакции (`status = 'sending'` / `'skipped'`):**
   - Склеенная пачка сообщений передаётся в `ChatOrchestrator::process_turn` (с ограничением `Semaphore(1)` на параллельные запросы к локальной LLM, чтобы CPU-модель не уходила в таймаут).
   - Если модель возвращает `[[NO_REPLY]]` (отвечать не требуется по смыслу контекста), все сообщения пачки переводятся в `status = 'skipped'` с пометкой `skip_reason = 'no_reply'`.
   - Если ответ сгенерирован, текст пузырей и целевой `reply_to_external_id` сохраняются в `tg_message_queue` со статусом `'sending'`.
5. **Фаза 5 — Отправка и подтверждение доставки (`status = 'sent'`):**
   - Для каждого пузыря включается индикатор **«печатает...»**, выполняется отправка в Telegram (`send_message`).
   - Только после получения реального `Ok(sent_external_msg_id)` от сервера Telegram запись переводится в финальный статус **`status = 'sent'`** с сохранением `sent_external_msg_id` и `sent_at`, а через 12 секунд статус присутствия переводится в `UpdateStatus { offline: true }`.
   - При сетевом сбое во время отправки статус возвращается в `'pending'` с увеличением `retry_count` и пересчётом `respond_after` по экспоненциальному бэкоффу (и последующей сверкой свежей истории перед повторной отправкой).

---

## Часть 1. Схема базы данных SQLite (`crates/persona-core/src/db.rs`)

Добавить идемпотентную миграцию таблицы `tg_message_queue`:

```sql
CREATE TABLE IF NOT EXISTS tg_message_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel TEXT NOT NULL,                 -- 'mtproto' | 'bot_api'
    chat_id INTEGER NOT NULL,
    chat_type TEXT NOT NULL,               -- 'private' | 'group' | 'channel'
    tg_user_id TEXT NOT NULL,
    tg_username TEXT,
    display_name TEXT,
    external_msg_id INTEGER NOT NULL,
    reply_to_external_id INTEGER,
    text TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending', -- 'pending' | 'processing' | 'sending' | 'sent' | 'skipped' | 'ignored'
    wait_reason TEXT NOT NULL DEFAULT 'active_dialog', -- 'active_dialog' | 'sleep_window' | 'owner_intervention' | 'boundary_cooldown' | 'network_retry'
    respond_after INTEGER NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0,
    planned_reply_json TEXT,               -- JSON со сгенерированными пузырями (для выживания при обрыве во время отправки)
    sent_external_msg_id INTEGER,
    skip_reason TEXT,
    received_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    sent_at TEXT,
    UNIQUE(channel, chat_id, external_msg_id)
);

CREATE INDEX IF NOT EXISTS idx_tg_queue_due
    ON tg_message_queue(channel, status, respond_after);

CREATE INDEX IF NOT EXISTS idx_tg_queue_chat_status
    ON tg_message_queue(channel, chat_id, status);
```

---

## Часть 2. Модуль очереди состояний (`crates/persona-core/src/tg_queue.rs`)

Реализовать в `persona-core` чистый, покрытый тестами слой работы с `tg_message_queue`:
1. `QueueStatus` (`Pending`, `Processing`, `Sending`, `Sent`, `Skipped`, `Ignored`) и `WaitReason` (`ActiveDialog`, `SleepWindow`, `OwnerIntervention`, `BoundaryCooldown`, `NetworkRetry`).
2. `enqueue_incoming(...)`:
   - Вставляет входящее сообщение с `INSERT OR IGNORE` (идемпотентность при повторном `catch_up`).
   - Обновляет `respond_after = max(respond_after, new_respond_after)` для всех активных `'pending'`-записей того же `(channel, chat_id)`, чтобы пачка дописываемых подряд реплик ушла в работу единым блоком.
3. `claim_due_chat_batch(pool, channel, now_ts)`:
   - Атомарно в транзакции SQLite выбирает следующий `chat_id`, у которого есть сообщения в `status = 'pending'` с `respond_after <= now_ts` (и нет зависших `'processing'`/`'sending'`), переводит все `'pending'`-сообщения этого чата в `'processing'` и возвращает их в строгом порядке `external_msg_id ASC`.
4. `save_planned_reply(pool, ids, planned_json)`: переводит записи в `'sending'` и сохраняет JSON сгенерированных пузырей.
5. `mark_batch_sent(pool, ids, sent_external_msg_id, sent_at)`: фиксирует финальный статус `'sent'`.
6. `mark_batch_skipped(pool, ids, reason)` и `requeue_batch_on_error(pool, ids, next_respond_after)`: обработка `[[NO_REPLY]]` и сетевых повторов.
7. `recover_interrupted_jobs(pool, channel, now_ts)`: при старте `persona-tg-bot` возвращает зависшие после аварийного рестарта записи из `'processing'`/`'sending'` обратно в `'pending'` с проверкой свежей истории перед повторной отправкой.
8. `max_known_external_msg_id(pool, channel, chat_id)`: возвращает максимальный `external_msg_id` для данного чата (из `tg_message_queue` и `telegram_chats`), чтобы резервный опрос истории запрашивал только новые сообщения (`msg_id > max_known_id`).

---

## Часть 3. Рефакторинг `crates/persona-tg` и отображение в `/admin`

1. **`crates/persona-tg/src/mtproto.rs`:**
   - **Полностью удалить `poll_unread_dialogs` и любой циклический опрос (`iter_dialogs` / `iter_messages` по таймеру)**, чтобы исключить риск `FLOOD_WAIT` и антиспам-ограничений Telegram на пользовательском аккаунте.
   - Приёмник обновлений (`updates.next().await`) работает исключительно на нативной push-подписке MTProto (`stream_updates` с `catch_up: true` при подключении) в выделенном непрерывном цикле **без прерывающих таймеров `tokio::select!`**, вызывая `updates.sync_update_state().await`, классификатор задержки и `tg_queue::enqueue_incoming(...)` (игнорируя сервисный аккаунт `777000` и свой собственный `me_id`).
   - Воркер диспетчера раз в `1` секунду опрашивает `tg_queue::claim_due_chat_batch(...)` под `Semaphore(1)`, включает «в сети» (`UpdateStatus { offline: false }`) + `mark_as_read`, вызывает оркестратор, отправляет пузыри и фиксирует `'sent'` в SQLite.
   - Защитить `note_sent_reply` в `crates/persona-tg/src/main.rs` от пустого `person_id` (`if person_id.trim().is_empty() { return Ok(()); }`), чтобы исключить `FOREIGN KEY constraint failed` при отклонении сообщения через `InputGuard`.
2. **`crates/persona-tg/src/bot_api.rs`:**
   - Перевести приём и доставку в контуре `Bot API` на ту же очередь `tg_queue` (`channel = 'bot_api'`).
3. **Конфигурация (`crates/persona-core/src/config.rs` и `config.example.toml`):**
   - Добавить в `TelegramConfig` параметр `#[serde(default = "default_boundary_cooldown_secs")] pub boundary_cooldown_secs: u64` (по умолчанию `1800` сек = 30 минут).
4. **Интеграция в `/admin` (`crates/persona-web/src/admin.rs`):**
   - Добавить эндпоинт `GET /api/v1/admin/tg-queue` (список последних 50 записей очереди со статусами и `wait_reason`) и `POST /api/v1/admin/tg-queue/{chat_id}/flush` (кнопка «Ответить прямо сейчас» для владелицы, выставляющая `respond_after = now` для `'pending'`-сообщений чата).

---

## Часть 4. Тесты и проверка
1. Unit-тесты в `persona-core` (`tg_queue.rs`) на все переходы статусов (`pending -> processing -> sending -> sent, pending -> skipped, network_retry`, идемпотентность дублей `external_msg_id`, `max_known_external_msg_id` и `recover_interrupted_jobs`).
2. Обновление `docs/SPEC_9_SQLITE_MESSAGE_STATE_MACHINE.md` под реальные сигнатуры.
3. Финальный прогон: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
