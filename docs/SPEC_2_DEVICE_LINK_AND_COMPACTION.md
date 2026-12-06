# Техспека: сквозная идентификация, компакция контекста и защита чата в `persona-chat-platform`

## Инварианты проекта
- Rust `edition = "2024"`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде.
- Внешние адреса задаются раздельно через `host`, `port` и `endpoint`.

- Ответ в чате не выдаёт ИИ, модель, токены, сервер и внутренние адреса; инфраструктура остаётся за кадром (см. часть 3).

---

## Часть 1. Сквозная связка браузерных устройств (`DEV-XXXX-XXXX`)

### 1.1. Бэкенд (`crates/persona-core/src/identity_linker.rs`)
- Добавить `pub async fn create_device_link_code(pool: &SqlitePool, person_id: &str, web_user_id: &str) -> CoreResult<LinkCodeResponse>`:
  - Генерирует криптографический код формата `DEV-XXXX-XXXX` (алфавит `CODE_ALPHABET`), сохраняет в `identity_links` (`method = 'invite_code'`, `status = 'pending'`, TTL 15 минут).
- Добавить `pub async fn claim_device_link_code(pool: &SqlitePool, current_person_id: &str, raw_code: &str) -> CoreResult<String>`:
  - Проверяет валидность и срок действия `DEV-XXXX-XXXX`, при `target_person_id != current_person_id` вызывает `merge_person_records(pool, &target_person_id, current_person_id)` и помечает запись `status = 'confirmed'`.

### 1.2. Веб-маршруты и UI (`crates/persona-web/`)
- В `handlers.rs` и `main.rs` добавить защищённые CSRF-токеном маршруты:
  - `POST /api/v1/device-link/create` -> возвращает `LinkCodeResponse`.
  - `POST /api/v1/device-link/claim` -> принимает `{"code": "DEV-XXXX-XXXX"}`, сливает текущий профиль с целевым и возвращает `{"person_id": "...", "status": "linked"}`.
- В `assets/index.html`, `style.css`, `app.js`:
  - В модальном окне `#profile-modal` добавить кнопку «Код для другого устройства» (показывает сгенерированный `DEV-XXXX-XXXX`) и поле ввода кода с кнопкой «Связать» (после успешной привязки обновляет ленту через `GET /api/v1/history`).

---

## Часть 2. Компакция контекста и медиа-свёртка (`crates/persona-core/src/orchestrator.rs`)

### 2.1. Конфигурация (`crates/persona-core/src/config.rs`)
- В `LlmConfig` добавить опциональные поля с дефолтами (`#[serde(default)]`):
  - `slot_ctx_tokens: usize` (default `8192`)
  - `compaction_threshold_ratio: f32` (default `0.75`)

### 2.2. Свёртка контекста при достижении 75% слота (`orchestrator.rs`)
- В `messages` в БД хранить текстовые якоря медиа-вложений (`[Фото: ...]`, `[Голосовое: ...]`), не дублируя тяжёлые base64-данные в историю прошлых ходов.
- Перед отправкой запроса в `LlmClient` оценивать суммарный объём токенов (`system_prompt + memory_context + recent_messages`).
- Если оценка превышает `slot_ctx_tokens * compaction_threshold_ratio` (~6144 токенов):
  - Оставлять последние 6 реплик дословно, а более старую часть диалога сворачивать через быстрый вызов `LlmClient` в краткую сводку фактов и подставлять её единым системным блоком перед последними репликами.

### 2.3. Политика при переполнении слота
- Вход реплики до записи в БД сводится к якорям медиа и обрезается до `server.max_message_chars` (по границам UTF-8).
- В промпте ограничены: реплика истории и reasoning-след — 2000 символов, сводка — 1200, память — 2000, пользовательский блок — `slot_ctx_tokens * 3 / 2` символов.
- Если шлюз отвечает ошибкой переполнения, выполняются два повтора: без истории и сводки, затем с урезанным системным промптом.
- После трёх неудач показывается короткая человечная реплика (см. 3.3); она пишется в SQLite как обычный ответ, но не попадает в Hindsight/Qdrant.

---

## Часть 3. Защита от спама, переполнения и сокрытие ИИ

### 3.1. Исходная идея
При большом тексте, картинках, спаме и когда компакция не помогла, бот остаётся естественным собеседником: просит сузить вопрос или коротко повторить, но не проговаривает, что он ИИ, какая модель, слот или сервер задействованы.

### 3.2. Периметр
- Вход: Input Guard из `AGENTS.md`, якоря медиа и лимит `server.max_message_chars` (см. 2.3).
- Выход: `thought_fallback`, проверка утечки системного промпта и DLP внутренних IP/портов из `AGENTS.md`.
- Память: в Hindsight/Qdrant только реплики с `trust_score >= 70`, прошедшие guards; деградировавший ответ (`GeneratedReply.degraded`) в память не идёт (см. 2.3).
- Логи: только `person_id` и уровень деградации, без текста сообщения.

### 3.3. Анти-раскрытие в ответе
Не использовать слова «ИИ», «искусственный интеллект», «модель», «контекст», «токены», «сервер», «лимит», «ошибка», «система». Готовые реплики лежат в `OVERFLOW_FALLBACKS` (`crates/persona-core/src/llm_client.rs`) и проходят тот же Output Guard, что и обычный ответ.

---

## Часть 4. Проверка
- Выполнить `cargo test --workspace` и `cargo clippy --workspace --all-targets -- -D warnings`.
