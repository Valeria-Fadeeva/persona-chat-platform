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
     - `owner_intervention` — вмешательство владелицы (`ManualPause`): `respond_after = manual_pause_until`; если владелица сама ответила в чате, пачка переводится в `status = 'skipped'` с `skip_reason = 'owner_override'`.
     - `boundary_cooldown` — токсичность, спам или общение с «чемоданом без ручки» (когда `InputGuard` / `trust_score` фиксирует нарушение границ или навязчивый флуд): увеличенная пауза охлаждения (`boundary_cooldown_secs`, по умолчанию 1800 сек).
     - `ignored` — забаненный пользователь записывается сразу в `status = 'ignored'`.
3. **Фаза 3 — Пробуждение по таймауту (`status = 'pending'` -> `'processing'`):**
   - Как только наступает `now >= respond_after`, фоновый диспетчер переводит все накопившиеся `'pending'`-сообщения данного `chat_id` в статус `'processing'`.
   - **Только в этот момент** для MTProto включается статус **«в сети»** (`UpdateStatus { offline: false }`) и ставятся **две галочки «прочитано»** (`mark_as_read`) — имитируя живого человека, который открыл мессенджер.
4. **Фаза 4 — Генерация ответа и решение о реакции (`status = 'sending'` / `'skipped'`):**
   - Склеенная пачка сообщений передаётся в `ChatOrchestrator::process_turn` под общим `Semaphore(1)`, чтобы оба контура не обращались к локальной LLM одновременно.
   - Если модель возвращает `[[NO_REPLY]]` (отвечать не требуется по смыслу контекста), все сообщения пачки переводятся в `status = 'skipped'` с пометкой `skip_reason = 'no_reply'`.
   - Если ответ сгенерирован, текст пузырей и целевой `reply_to_external_id` сохраняются в `tg_message_queue` со статусом `'sending'`.
5. **Фаза 5 — Отправка и подтверждение доставки (`status = 'sent'`):**
   - Для каждого пузыря включается индикатор **«печатает...»**, выполняется отправка в Telegram (`send_message`).
   - Только после получения реального `Ok(sent_external_msg_id)` от сервера Telegram запись переводится в финальный статус **`status = 'sent'`** с сохранением `sent_external_msg_id` и `sent_at`, а через 12 секунд статус присутствия переводится в `UpdateStatus { offline: true }`.
   - При сетевом сбое во время отправки статус возвращается в `'pending'` с увеличением `retry_count` и пересчётом `respond_after` по экспоненциальному бэкоффу (и последующей сверкой свежей истории перед повторной отправкой).

---

## Часть 1. Схема базы данных SQLite (`migrations/0005_tg_message_queue.sql`)

Миграция идемпотентна, содержит `CHECK`-ограничения для допустимых статусов и индексы для диспетчера:

```sql
CREATE TABLE IF NOT EXISTS tg_message_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel TEXT NOT NULL CHECK (channel IN ('mtproto', 'bot_api')),
    chat_id INTEGER NOT NULL,
    chat_type TEXT NOT NULL CHECK (chat_type IN ('private', 'group', 'channel')),
    tg_user_id TEXT NOT NULL,
    tg_username TEXT,
    display_name TEXT,
    external_msg_id INTEGER NOT NULL,
    reply_to_external_id INTEGER,
    text TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'sending', 'sent', 'skipped', 'ignored')),
    wait_reason TEXT NOT NULL DEFAULT 'active_dialog'
        CHECK (wait_reason IN ('active_dialog', 'sleep_window', 'owner_intervention', 'boundary_cooldown', 'network_retry')),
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

Модуль не знает о Telegram-клиентах: он только атомарно меняет статусы в SQLite. Оба контура (`mtproto` и `bot_api`) используют одну и ту же таблицу и один и тот же набор переходов, поэтому рестарт процесса не теряет накопленную пачку.

Реализованные публичные элементы:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueChannel {
    Mtproto,
    BotApi,
}

impl QueueChannel {
    pub fn as_str(self) -> &'static str;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueStatus {
    Pending,
    Processing,
    Sending,
    Sent,
    Skipped,
    Ignored,
}

impl QueueStatus {
    pub fn as_str(self) -> &'static str;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    ActiveDialog,
    SleepWindow,
    OwnerIntervention,
    BoundaryCooldown,
    NetworkRetry,
}

impl WaitReason {
    pub fn as_str(self) -> &'static str;
}

#[derive(Debug, Clone)]
pub struct QueuedMessage {
    pub id: i64,
    pub channel: QueueChannel,
    pub chat_id: i64,
    pub chat_type: String,
    pub tg_user_id: String,
    pub tg_username: Option<String>,
    pub display_name: Option<String>,
    pub external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub text: String,
    pub status: QueueStatus,
    pub wait_reason: WaitReason,
    pub respond_after: i64,
    pub retry_count: i32,
    pub planned_reply_json: Option<String>,
    pub sent_external_msg_id: Option<i64>,
    pub skip_reason: Option<String>,
    pub received_at: String,
    pub updated_at: String,
    pub sent_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IncomingMessage<'a> {
    pub channel: QueueChannel,
    pub chat_id: i64,
    pub chat_type: &'a str,
    pub tg_user_id: &'a str,
    pub tg_username: Option<&'a str>,
    pub display_name: Option<&'a str>,
    pub external_msg_id: i64,
    pub reply_to_external_id: Option<i64>,
    pub text: &'a str,
    pub status: QueueStatus,
    pub wait_reason: WaitReason,
    pub respond_after: i64,
    pub received_at: &'a str,
}
```

Функции:

```rust
pub async fn enqueue_incoming(pool: &SqlitePool, msg: IncomingMessage<'_>) -> CoreResult<bool>;

pub async fn claim_due_chat_batch(
    pool: &SqlitePool,
    channel: QueueChannel,
    now_ts: i64,
) -> CoreResult<Vec<QueuedMessage>>;

pub async fn save_planned_reply(
    pool: &SqlitePool,
    ids: &[i64],
    planned_json: &str,
) -> CoreResult<()>;

pub async fn mark_batch_sent(
    pool: &SqlitePool,
    ids: &[i64],
    sent_external_msg_id: i64,
    sent_at: &str,
) -> CoreResult<()>;

pub async fn mark_batch_skipped(pool: &SqlitePool, ids: &[i64], reason: &str) -> CoreResult<()>;

pub async fn requeue_batch_on_error(
    pool: &SqlitePool,
    ids: &[i64],
    next_respond_after: i64,
) -> CoreResult<()>;

pub async fn recover_interrupted_jobs(
    pool: &SqlitePool,
    channel: QueueChannel,
    now_ts: i64,
) -> CoreResult<u64>;

pub async fn pending_ids_for_chat(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
) -> CoreResult<Vec<i64>>;

pub async fn max_known_external_msg_id(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
) -> CoreResult<Option<i64>>;

pub async fn list_recent(pool: &SqlitePool) -> CoreResult<Vec<QueuedMessage>>;

pub async fn flush_chat(pool: &SqlitePool, chat_id: i64, now_ts: i64) -> CoreResult<u64>;
```

Поведение:
1. `enqueue_incoming(...)` вставляет сообщение с `INSERT OR IGNORE` (идемпотентность при повторном `catch_up`) и обновляет `respond_after = max(respond_after, new_respond_after)` для всех активных `'pending'`-записей того же `(channel, chat_id)`.
2. `claim_due_chat_batch(...)` атомарно выбирает чат с `'pending'` и `respond_after <= now_ts`, пропускает чаты, где уже есть зависшие `'processing'`/`'sending'`, переводит всю пачку в `'processing'` и возвращает строки в порядке `external_msg_id ASC`.
3. `save_planned_reply(...)` переводит пачку в `'sending'` и сохраняет JSON.
4. `mark_batch_sent(...)` фиксирует финальный статус `'sent'`, `sent_external_msg_id` и `sent_at`.
5. `mark_batch_skipped(...)` и `requeue_batch_on_error(...)` обрабатывают осознанное молчание, перехват владельцы и сетевые повторы.
6. `recover_interrupted_jobs(...)` при старте `persona-tg-bot` возвращает зависшие после рестарта `'processing'`/`'sending'` в `'pending'` с `wait_reason = 'network_retry'` и увеличенным `retry_count`.
7. `max_known_external_msg_id(...)` учитывает очередь и кэш `telegram_chats`, чтобы `catchup` читал только новые `msg_id`.
8. `pending_ids_for_chat(...)`, `list_recent(...)` и `flush_chat(...)` обслуживают перехват владельцы и административный экран.

---

## Часть 3. Рефакторинг `crates/persona-tg` и отображение в `/admin`

### 3.1. `crates/persona-tg/src/main.rs`
- Удалены RAM-дебаунсер `TgDebouncer`, `PendingPayloads`, `defer_message`, `take_deferred` и старая generic-отправка `deliver_reply`.
- Добавлен общий `LlmSemaphore = Arc<Semaphore>`, передаваемый в оба контура; он ограничивает одновременный вызов `ChatOrchestrator::process_turn` (`Semaphore(1)`).
- `generate_telegram_reply(...)` возвращает `GeneratedReply { person_id, bubbles, skip_reason }`. `skip_reason` принимает значения `sleep_window`, `blocked`, `input_guard`, `no_reply`.
- `note_sent_reply(...)` защищён от пустого `person_id` и не вызывает `upsert_telegram_chat(...)` при отклонённых/пропущенных сообщениях.

### 3.2. `crates/persona-tg/src/queue.rs`
Общий модуль обоих контуров:

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedBubble {
    pub text: String,
    pub typing_ms: u64,
    pub reply_to_external_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitDecision {
    pub status: QueueStatus,
    pub wait_reason: WaitReason,
    pub respond_after: i64,
}

pub fn encode_planned_reply(
    bubbles: Vec<OutgoingBubble>,
    reply_to_external_id: Option<i64>,
) -> anyhow::Result<String>;

pub fn decode_planned_reply(json: &str) -> anyhow::Result<Vec<PlannedBubble>>;

pub fn queued_to_batch(rows: &[QueuedMessage]) -> anyhow::Result<MergedTgBatch>;

pub async fn classify_incoming(
    cfg: &AppConfig,
    pool: &SqlitePool,
    chat_id: i64,
    tg_user_id: &str,
    text: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<WaitDecision>;

pub async fn enqueue(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
    chat_type: &str,
    tg_user_id: &str,
    tg_username: Option<&str>,
    display_name: Option<&str>,
    external_msg_id: i64,
    reply_to_external_id: Option<i64>,
    text: &str,
    decision: WaitDecision,
    now: DateTime<Utc>,
) -> anyhow::Result<bool>;

pub async fn mark_owner_takeover(
    pool: &SqlitePool,
    channel: QueueChannel,
    chat_id: i64,
) -> anyhow::Result<()>;

pub fn retry_respond_after(retry_count: i32, now_ts: i64) -> i64;
```

Порядок классификации фиксирован: бан → `InputGuard` / `trust_score < 70` → ручная пауза → ночное окно → обычный дебаунс. `planned_reply_json` содержит массив `PlannedBubble`; `reply_to_external_id` проставляется только первому пузырю.

### 3.3. `crates/persona-tg/src/mtproto.rs`
- Приёмник `updates.next().await` работает в непрерывном цикле **без прерывающих таймеров `tokio::select!`**; он только читает обновления, синхронизирует состояние `updates.sync_update_state().await` и записывает сообщения в `tg_message_queue`.
- Диспетчер отдельно тикает раз в 1 секунду, вызывает `tg_queue::claim_due_chat_batch(...)`, включает «в сети» и `mark_as_read`, берёт `LlmSemaphore`, генерирует ответ, сохраняет `planned_reply_json`, отправляет пузыри, фиксирует `'sent'` и через `OfflineGuard` гасит онлайн через 12 секунд.
- `poll_unread_dialogs` удалён; `iter_dialogs` остался только как on-demand fallback для резолва `PeerRef`, а `iter_messages` вызывается только после паузы/повтора.
- Входящие сообщения от `777000` и от собственного аккаунта игнорируются; исходящие сообщения владелицы вызывают `record_owner_override` и `queue::mark_owner_takeover`.

### 3.4. `crates/persona-tg/src/bot_api.rs`
- Приём `getUpdates` и диспетчер очереди разведены по разным задачам: polling-приёмник пишет сообщения в `tg_message_queue` (`channel = 'bot_api'`), а отдельный таскер каждые 1 секунду забирает `claim_due_chat_batch(...)`.
- `run_bot_api(...)` теперь имеет сигнатуру `run_bot_api(cfg, orchestrator, proactive_lock, llm_sem)`.
- Catchup через `getUpdates` выполняется только после паузы, cooldown, network retry или восстановления после рестарта.

### 3.5. Конфигурация (`crates/persona-core/src/config.rs` и `config.example.toml`)
- Добавлен параметр `TelegramConfig::boundary_cooldown_secs: u64` с `#[serde(default = "default_boundary_cooldown_secs")]` и значением по умолчанию `1800`.
- `AppConfig::validate` запрещает `boundary_cooldown_secs = 0`.

### 3.6. Интеграция в `/admin` (`crates/persona-web/src/handlers.rs`, `crates/persona-web/src/main.rs`)
- `GET /api/v1/admin/tg-queue` — последние 50 записей очереди с полями `id`, `channel`, `chat_id`, `tg_user_id`, `text`, `status`, `wait_reason`, `respond_after`, `retry_count`, `skip_reason`, `received_at`.
- `POST /api/v1/admin/tg-queue/{chat_id}/flush` — выставляет `respond_after = now` и `wait_reason = 'active_dialog'` для `'pending'`-сообщений чата, возвращает `{"flushed": <count>}`.
- Оба маршрута закрыты `require_owner_session(...)`, а изменяющий маршрут дополнительно проверяет `verify_admin_csrf(...)`.

---

## Часть 4. Тесты и проверка
1. Unit-тесты в `persona-core` (`tg_queue.rs`) покрывают переходы статусов (`pending -> processing -> sending -> sent`, `pending -> skipped`, `network_retry`), идемпотентность дублей `external_msg_id`, `max_known_external_msg_id` и `recover_interrupted_jobs`.
2. Тесты `persona-tg` покрывают сериализацию `planned_reply_json` (только первый пузырь получает `reply_to_external_id`) и ограничение экспоненциального retry-бэкоффа.
3. Тест `persona-web` (`handlers::tests::admin_tg_queue_lists_owner_rows_and_flushes_pending`) проверяет, что административный список возвращает очередь чата, а `POST /api/v1/admin/tg-queue/{chat_id}/flush` с владелицейской сессией и CSRF сдвигает `respond_after` накопленного `'pending'`-сообщения в настоящее время.
4. Ручная проверка: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace -- --quiet`.

---

## Not done / Deferred
- Кнопка «Ответить прямо сейчас» в HTML/JS панели `/admin` не добавлена: реализован серверный endpoint и JSON-ответ. Причина: фронтенд-часть `/admin` не входила в минимальный сквозной срез SQLite-машины состояний и требует отдельного UI-изменения.
