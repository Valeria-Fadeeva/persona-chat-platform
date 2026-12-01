# TODO.md — Пошаговый план реализации `persona-chat-platform`

Этот документ составлен для автономного ИИ-агента (`Qwen 3.8 Flash Next` в среде `OMP`) на основе актуального `SPEC.md` (с подключением к `ai-gateway :11440`, Telegram-стилем, `Reply`, сквозной идентификацией `Web -> Telegram` и 9-уровневой защитой) и `AGENTS.md`.

---

## Инварианты выполнения (проверять перед каждым коммитом)
* [ ] В папке `persona-chat-platform` отсутствуют файлы системного индексатора Melawy Linux (`melawy-doc-indexer-*`, `PKGBUILD`, `.hook`).
* [ ] Во всех `Cargo.toml` установлена редакция `edition = "2024"` и лицензия `AGPL-3.0-or-later`.
* [ ] Все зависимости добавлены строго через CLI (`cargo add <crate> [--features ...]`), без ручного указания версий.
* [ ] В конфигурации и коде нет захардкоженных URL-строк (везде раздельные `host`, `port`, `endpoint`).
* [ ] В продакшен-коде (`crates/*/src/**`) отсутствуют `.unwrap()` и `.expect()` — только `thiserror` / `anyhow`.
* [ ] Все запросы в LLM идут через `ai-gateway` (`127.0.0.1:11440`) с заголовками `X-Trust-Tier: untrusted_persona` и `X-Session-Id` и явно заданной моделью персонажа (без `auto` и `tools`).
* [ ] Любые выборки из SQLite, `Qdrant` и `Hindsight` строго изолированы по `person_id`.
* [ ] После завершения каждого этапа успешно проходят `cargo check --workspace` и `cargo test --workspace`.

---

## Этап 0 и Этап 1. Проверка разделения проектов и инициализация Workspace
* [ ] Убедиться, что артефакты `melawy-doc-indexer` перенесены в `../melawy-doc-indexer/`, а в `persona-chat-platform` остались только файлы платформы общения (`SPEC.md`, `AGENTS.md`, `LICENSE`, `config.example.toml`, `migrations/0001_init.sql`, `prompts/persona_system.md`, `systemd/persona-web.service`, `setup_workspace.sh`).
* [ ] Запустить `./setup_workspace.sh` (или инициализировать Cargo workspace `resolver = "3"`, `edition = "2024"`, `AGPL-3.0-or-later` с крейтами `persona-core`, `persona-security`, `persona-web`, `persona-tg` через `cargo add`).
* [ ] Реализовать в `persona-core/src/config.rs` строгую загрузку и валидацию `config.toml` с раздельными `host`, `port`, `endpoint` (включая `trust_tier_header` и `trust_tier_value` в `[llm]`).
* [ ] Проверить компиляцию каркаса: `cargo check --workspace`.

---

## Этап 2. Ядро памяти, сквозная идентификация (`Web -> Telegram`), пол, время и клиент `ai-gateway` (`persona-core`)
* [ ] **SQLite WAL и миграции (`db.rs`):**
  * Настроить `SqlitePool` с обязательными `PRAGMA` (`journal_mode = WAL`, `synchronous = NORMAL`, `foreign_keys = ON`, `busy_timeout = 5000`, `cache_size = -65536`, `temp_store = MEMORY`) и автоприменением `migrations/0001_init.sql`.
  * Реализовать CRUD для `persons`, `users`, `identity_links`, `sessions`, `messages`, `memory_items` и `security_events`.
* [ ] **Экспорт датасета (`export.rs`):**
  * Реализовать выгрузку чистых диалогов в ChatML JSONL (`--only-clean`, `--min-turns`).
* [ ] **Кэш локального времени (`time_context.rs`):**
  * Парсинг `timezone` (`chrono_tz::Tz`), округление вниз до `time_cache_bucket_minutes` (10 мин) для попадания в `--cache-prompt` `llama.cpp`.
* [ ] **Естественный детектор пола (`gender_detector.rs`):**
  * Морфологический анализ маркеров первого лица без опоры на ник/аватарку; обновление `persons.detected_gender` при `gender_confidence >= 0.85`.
* [ ] **Умная типизированная память (`memory_engine.rs`, `weibull.rs`):**
  * Кривые затухания Вейбулла `W(t) = exp(-(t / eta)^k)` для `Profile`, `Relationship`, `Preference`, `Fact`, `Event`, `Context`.
  * Конечный автомат для `Commitment` (`open` -> `done` / `expired` / `cancelled`), шкала доверия `VeracityWeight`, `Supersession` по `subject_key` и `Temporal Recall Lane` строго по `person_id`.
* [ ] **Сквозная идентификация (`identity_linker.rs`):**
  * Уровень 1: одноразовые инвайт-коды `TG-XXXX-XXXX` (TTL 24ч, `confidence = 1.0`).
  * Уровень 2: извлечение `@username` / контактов (`contact:telegram`, `confidence = 0.98`).
  * Уровень 3: вероятностный `Pattern Matching` с защитным порогом `>= 0.92` для автоматического слияния и `0.65..0.92` для мягкого уточнения.
  * Функция слияния профилей `merge_person_records` с перепривязкой `person_id` в SQLite, Qdrant и Hindsight.
* [ ] **Интеграция с `BGE-large` (`8081`), `Qdrant` (`6333`) и `Hindsight` (`8888`):**
  * Идемпотентная инициализация коллекции `social_chat_episodes` (`int8` + `always_ram: true`, индексы `person_id`, `user_id`, `channel`, `created_at_ts`) и банка `social-chat`.
  * `Polyphonic Recall` (4 параллельных канала) и неблокирующий `Async Retain` с **Memory Write Guard** (запись только при `trust_score >= 70` и прохождении `Input/Output Guard`).
* [ ] **Клиент `ai-gateway` (`127.0.0.1:11440`, `llm_client.rs`) и `Output Guard`:**
  * Обязательные заголовки `X-Trust-Tier: untrusted_persona` и `X-Session-Id: <canonical_person_id>`.
  * Гибридный роутер `Fast / Non-Thinking` (`max_tokens = 90`) vs `Thoughtful / Low-Reasoning` (`reasoning_budget = 120`, `max_tokens = 220`, скользящее окно `reasoning_trace`).
  * Постобработка: `thought_fallback`, `prompt_leak_check`, `dlp_sanitize`, пороговый `bubble_splitter` (`<= 90` символов склеивать, иначе до 2 баблов), `gender_guard` и `typing_delay_ms`.
* [ ] Написать unit-тесты в `persona-core` и запустить `cargo test -p persona-core`.

## Этап 3. 9-уровневая защита и `Input Guard` (`persona-security`)
* [ ] **Уровень 1–3:** Security headers (`CSP` с `nonce`, `X-Frame-Options: DENY`, `nosniff`, `Referrer-Policy`), лимит тела запроса (`16 КБ`) и сообщения (`1000` симв.), криптографические сессии (`OsRng` + `BLAKE3`, `HttpOnly; Secure; SameSite=Strict`), CSRF/Origin guard (`HMAC-SHA256`).
* [ ] **Уровень 4–6:** Proof-of-Work (`SHA-256 Hashcash`) с динамической сложностью при `trust_score < 70`, многоуровневый rate-limiter (`governor`), поведенческий антифрод с tarpit (`< 40`) и автобаном (`< 15`).
* [ ] **Уровень 7–9:** `input_guard.rs` (нормализация Unicode NFC, удаление zero-width/BiDi символов, вырезание спецтокенов Gemma/ChatML в тексте и цитатах `Reply`, детектор Base64-обфускации, семантическая проверка на джейлбрейк через `BGE-large`), очистка невалидного UTF-8 и журнал `security_events`.
* [ ] Написать unit-тесты и Red-Team кейсы в `persona-security` и запустить `cargo test -p persona-security`.

---

## Этап 4. Веб-сервер и UI в стиле Telegram (`persona-web`)
* [ ] Реализовать CLI (`clap`: `serve` и `export-jsonl`) и маршруты Axum (`/`, `/api/v1/session/challenge`, `/api/v1/session/init`, `/api/v1/history`, `/api/v1/tg-link`, `/ws/chat`, `/health`).
* [ ] Встроить фронтенд через `rust-embed` (без внешних CDN):
  * Экран знакомства (Landing View) с фоновым WebWorker для PoW.
  * Персональный мессенджер в стиле Telegram (статус `в сети / печатает...`, разделители дат, баблы с хвостиками и галочками `✓ / ✓✓`, полноценный `Reply` с плашкой цитирования и прокруткой к исходному сообщению, панель эмодзи/стикеров, модальное окно перехода в Telegram с кодом `TG-XXXX-XXXX`).
* [ ] Обеспечить строгий рендеринг пользовательского текста через `textContent` (защита от XSS).

---

## Этап 5. Каркас Telegram Userbot (`persona-tg`) и финальная проверка
* [ ] Реализовать в `persona-tg` конфигурацию подключения MTProto и интеграцию с `ChatOrchestrator` и `IdentityLinker` из `persona-core`.
* [ ] Реализовать `debouncer.rs` (5–8 сек) и `humanizer.rs` (`typing()`, проброс `reply_to_msg_id`, ночное расписание сна).
* [ ] Подготовить компилируемый слой адаптера под `grammers` (`grammers-client`, `grammers-session` на SQLite, `grammers-mtsender`, `grammers-tl-types`).
* [ ] Выполнить финальную проверку всего workspace:
  * `cargo check --workspace`
  * `cargo test --workspace`
  * `cargo clippy --workspace --all-targets -- -D warnings`
