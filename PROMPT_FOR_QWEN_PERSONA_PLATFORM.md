# Промпт запуска Qwen 3.8 Flash Next для реализации `persona-chat-platform` (с подключением к `ai-gateway :11440`)

Перед началом работы изучи `AGENTS.md`, `SPEC.md` и `TODO.md` в корне `persona-chat-platform`.

## Обязательные архитектурные инварианты
1. **Язык и редакция:** Rust `edition = "2024"`, лицензия `AGPL-3.0-or-later` (файл `LICENSE` обязателен).
2. **Управление зависимостями:** Категорически запрещено вписывать номера версий в `Cargo.toml` вручную. Используй строго `cargo add <crate> [--features ...]` и `cargo update` (или готовый `./setup_workspace.sh`).
3. **Раздельные параметры сети:** Запрещено хардкодить URL в виде цельных строк. Во всех структурах конфигурации и `config.example.toml` раздельно задаются `host`, `port` и `endpoint`.
4. **Интеграция с `ai-gateway` (`127.0.0.1:11440`):**
   * `persona-core` НЕ обращается напрямую в `llama-server` (`:11441`). Все LLM-запросы отправляются в единый шлюз `ai-gateway` (`host = "127.0.0.1"`, `port = 11440`, `chat_endpoint = "/v1/chat/completions"`, `models_endpoint = "/v1/models"`).
   * К каждому HTTP-запросу в `ai-gateway` обязательно добавляются заголовки:
     * `X-Trust-Tier: untrusted_persona`
     * `X-Session-Id: <canonical_person_id>`
   * Запрещено передавать `"model": "auto"` или `"tools"` в запросах от `persona-core` — используется явно заданная модель из `[llm]` (`WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf`).
5. **Безопасность и качество кода:**
   * Никаких `.unwrap()` и `.expect()` в продакшен-коде (`crates/*/src/**`). Используй `thiserror` в библиотеках (`persona-core`, `persona-security`) и `anyhow` в бинарниках (`persona-web`, `persona-tg`).
   * Изоляция данных строго по `person_id` во всех SQL-запросах (`SQLite WAL`) и фильтрах `Qdrant` / `Hindsight`.
   * Не записывать в `Hindsight` и `Qdrant` реплики, на которых сработал `Input/Output Guard` или `trust_score < 70` (`Memory Write Guard`).
   * Автоматическое слияние профилей `Web -> Telegram` без инвайт-кода (`TG-XXXX-XXXX`) разрешается только при `match_score >= 0.92`.

---

## Пошаговый план выполнения (с проверкой после каждой фазы)

### Фаза 0 и Фаза 1 — Аудит директории и каркас Cargo Workspace
1. Проверь корень `persona-chat-platform`: перенеси все файлы системного индексатора `melawy-doc-indexer` (`melawy-doc-indexer-SPEC.md` -> `SPEC.md`, `init-melawy-qdrant.sh`, `90-melawy-doc-indexer.hook`, `PKGBUILD`, `melawy-doc-indexer.*`) в соседнюю папку `../melawy-doc-indexer/`.
2. Инициализируй Cargo workspace (`resolver = "3"`, `edition = "2024"`, `license = "AGPL-3.0-or-later"`) с четырьмя крейтами (`persona-core`, `persona-security`, `persona-web`, `persona-tg`), используя `./setup_workspace.sh` или команды `cargo add`.
3. Проверь компиляцию: `cargo check --workspace`.

### Фаза 2 — Ядро памяти, сквозная идентификация и LLM-клиент (`persona-core`)
1. Реализуй `config.rs` с раздельными `host`, `port`, `endpoint` для `[llm]` (`127.0.0.1:11440`), `[memory.hindsight]` (`127.0.0.1:8888`, `bank_id = "social-chat"`), `[memory.bge]` (`127.0.0.1:8081`) и `[memory.qdrant]` (`127.0.0.1:6333`, `qdrant_collection = "social_chat_episodes"`).
2. Подключи пул `SQLite WAL` с обязательными `PRAGMA` и миграцией `migrations/0001_init.sql` (`persons`, `users`, `identity_links`, `sessions`, `messages`, `memory_items`, `security_events`), а также экспорт чистых диалогов в ChatML JSONL (`export-jsonl`).
3. Реализуй модули:
   * `time_context.rs` — округление времени до `time_cache_bucket_minutes` (10 мин) для попадания в `--cache-prompt` `llama.cpp`;
   * `gender_detector.rs` — морфологический анализ маркеров первого лица без опоры на ник/аватарку;
   * `weibull.rs` и `memory_store.rs` — кривые затухания Вейбулла, шкала доверия `VeracityWeight`, `Supersession` по `subject_key`, конечный автомат `Commitment` и `Temporal Recall Lane`;
   * `identity_linker.rs` — 3 уровня связывания `Web -> Telegram` (`TG-XXXX-XXXX`, точные контакты, вероятностный матчинг по `BGE` + фактам + стилю с порогом `0.92` / `0.65`) и слияние профилей `merge_person_records`;
   * `llm_client.rs` — клиент к `ai-gateway` (`:11440`) с заголовками `X-Trust-Tier: untrusted_persona` и `X-Session-Id`, гибридным роутером (`none` для `< 15` слов / `low` + `reasoning_budget = 120` + скользящее окно `reasoning_trace` для сложных), `thought_fallback`, пороговым `bubble_splitter` (`<= 90` символов склеивать обратно, `> 90` делить максимум на 2 бабла) и `gender_guard`;
   * `memory_clients.rs` — идемпотентная инициализация коллекции `social_chat_episodes` в `Qdrant` (`int8` scalar quantization + `always_ram: true`, индексы `person_id`, `user_id`, `channel`, `created_at_ts`), банка `social-chat` в `Hindsight`, `Polyphonic Recall` (4 параллельных канала) и неблокирующий `Async Retain` через `tokio::sync::mpsc`.
4. Напиши unit-тесты для `gender_detector`, `weibull`, `bubble_splitter`, `time_context` и `identity_linker`. Запусти `cargo test -p persona-core`.

### Фаза 3 — 9-уровневая защита (`persona-security`)
1. Реализуй `input_guard.rs` и `output_guard.rs` (нормализация Unicode NFC, удаление zero-width/BiDi символов, блокировка спецтокенов Gemma/ChatML в тексте и цитатах `Reply`, детектор Base64-обфускации, DLP-фильтр внутренних IP/портов и утечек `persona_system.md`).
2. Реализуй криптографические сессии (`OsRng` + `BLAKE3`), CSRF/Origin guard, PoW-челленджер (SHA-256 Hashcash с динамической сложностью при `trust_score < 70`), многоуровневый rate-limiter (`governor`) и скоринг `trust_score` с tarpit (`< 40`) и автобаном (`< 15`).
3. Покрой тестами (включая Red-Team кейсы на промпт-инъекции и Base64) и проверь `cargo test -p persona-security`.

### Фаза 4 — Веб-сервер и Telegram-подобный интерфейс (`persona-web`)
1. Реализуй Axum-сервер с эндпоинтами `/`, `/api/v1/session/init`, `/api/v1/history`, `/api/v1/tg-link`, `/ws/chat`, `/health`.
2. Встрой статику через `rust-embed` (без внешних CDN): экран знакомства + мессенджер в стиле Telegram (статус `в сети / печатает...`, баблы с хвостиками, цитирование `Reply` с прокруткой к исходному сообщению, панель эмодзи/стикеров и кнопка перехода в Telegram с кодом `TG-XXXX-XXXX`).
3. Обеспечь безопасный рендеринг через `textContent` и строгие заголовки CSP.

### Фаза 5 — Каркас Telegram Userbot (`persona-tg`) и финальная проверка
1. Создай компилируемый каркас крейта `persona-tg` (`debouncer.rs` на 5–8 сек, `humanizer.rs` с `typing` и ночным расписанием сна), подключённый к `ChatOrchestrator` и `IdentityLinker` из `persona-core`.
2. Выполни `cargo check --workspace` и `cargo test --workspace`, устрани все предупреждения компилятора.
