# Техническое задание (SPEC.md): Веб-платформа диалогового AI-компаньона с интерфейсом в стиле Telegram, сквозной идентификацией (`Web -> Telegram`), памятью Hindsight/Qdrant, 9-уровневой защитой и заделом под Telegram Userbot (`grammers`)

## 1. Общие положения и архитектурные инварианты
* **Назначение системы:** Автономный высокопроизводительный веб-сервис и чат-платформа на языке Rust (лендинг знакомства и мессенджер, визуально и функционально повторяющий Telegram Desktop/Web), объединяющий локальный инференс через шлюз `ai-gateway` (`127.0.0.1:11440` -> `WaifuGemma4-26b-a4b-v1-i1` на `llama.cpp` с гибридным управлением режимами мышления), когнитивную память `Hindsight` + `Qdrant` + `BGE-large`, локальное хранилище `SQLite WAL` с типизированной памятью, поддержкой цитирования (`Reply`), стикеров/эмодзи, сквозной идентификацией пользователя при переходе с сайта в реальный Telegram (`Identity Linking & Pattern Matching`) и модульную основу для подключения Telegram Userbot (`grammers`).
* **Разграничение контуров доверия (`Trusted Dev` vs `Untrusted Public`):**
  * Платформа `persona-chat-platform` работает в изолированном контуре недоверенного пользовательского ввода (`untrusted_persona`), физически и логически отделённом от контура разработки (`OMP`).
  * Обращения в LLM идут через единый шлюз `ai-gateway` (`:11440`) с принудительной привязкой только к модели персонажа (`WaifuGemma4-26b-a4b-v1-i1`), без доступа к `"model": "auto"`, тяжёлым моделям разработки и инструментам (Tools/MCP).
  * Для локального хранилища используется исключительно связка `SQLite WAL + Qdrant + Hindsight` (`PGVector` исключён как избыточный для данного сервиса).
* **Лицензия:** `AGPL-3.0-or-later` (обязательный файл `LICENSE` в корне workspace).
* **Редакция языка:** Rust `edition = "2024"`.
* **Правило управления зависимостями:** Запрещено вручную вписывать номера версий библиотек в `Cargo.toml`. Все зависимости добавляются строго CLI-командами `cargo add <crate> [--features ...]` и обновляются через `cargo update`.
* **Конфигурация сетевых адресов:** В `config.toml` и структурах Rust запрещено хардкодить URL в виде единых строк. Для каждого внешнего сервиса раздельно задаются `host`, `port` и `endpoint` (path).

---

## 2. Структура Cargo Workspace
Проект организуется как единый Cargo Workspace (`[workspace]`, `resolver = "2"`), чтобы логика диалогов, памяти, цитирования, сквозного связывания профилей (`Web <-> Telegram`), двустороннего AI-файрвола и модели не дублировалась при добавлении Telegram-клиента:

```text
persona-chat-platform/
├── Cargo.toml                  # Workspace manifest (AGPL-3.0-or-later, edition 2024)
├── LICENSE                     # Полный текст GNU AGPL-3.0-or-later
├── config.example.toml         # Эталонный конфиг с раздельными host / port / endpoint
├── prompts/
│   └── persona_system.md       # Системный промпт персонажа (загружается с диска с hot-reload)
├── crates/
│   ├── persona-core/           # Ядро: конфиг, SQLite WAL + JSONL, типизированная память, сквозная идентификация (Web<->TG), детектор пола, кэш времени, гибридный LLM-клиент (через ai-gateway), Output Guard, Hindsight/Qdrant, оркестратор диалога
│   ├── persona-security/       # 9-уровневая система защиты, Input Guard (Unicode/Base64/BGE), PoW-капча, антифрод, поведенческий скоринг
│   ├── persona-web/            # Бинарник: HTTP/WebSocket веб-сервер (Axum), встроенный фронтенд в стиле Telegram (лендинг + чат с Reply)
│   └── persona-tg/             # Задел (каркас крейта): адаптер для Telegram Userbot на базе grammers (v0.12+)
└── migrations/                 # SQL-миграции для SQLite WAL
```

---

## 3. Интеграция с локальной инфраструктурой (контракты API)

### 3.1. LLM-бэкенд (через `ai-gateway` `:11440` -> `llama.cpp` `:11441` `WaifuGemma4-26b-a4b-v1-i1`)
* **Параметры подключения в `[llm]`:**
  * `host`: `"127.0.0.1"`
  * `port`: `11440` (единый шлюз `ai-gateway`, обеспечивающий потоковый `Stream Guard`, аудит контура и управление питанием; допускается переключение на прямой порт `11441` только в отладочном режиме)
  * `chat_endpoint`: `"/v1/chat/completions"`
  * `models_endpoint`: `"/v1/models"`
  * `model_name`: `"WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf"`
  * `thinking_word_threshold`: `15` (порог длины входящего сообщения для активации короткого ризонинга)
  * `thinking_budget_tokens`: `120` (жёсткий лимит токенов на блок `<|channel>thought` при сложном запросе)
  * `preserve_thinking_window`: `2` (количество последних ходов ассистента, для которых сохраняется `reasoning_trace` в истории)
* **Контроль целостности весов (Supply Chain Security):**
  * В конфигурации и скриптах деплоя фиксируется эталонный `sha256` файла модели `WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf` для защиты от подмены весов.
* **Гибридный маршрутизатор режимов мышления (Per-Request Routing):**
  Сервер `llama-server` запускается с флагами `--reasoning on --reasoning-preserve --reasoning-format auto` и поддержкой `preserve_thinking`. Перед каждым запросом `persona-core` выбирает режим генерации:
  1. **Быстрый диалоговый режим (`Fast / Non-Thinking`):** активируется для коротких и бытовых реплик (`< thinking_word_threshold` слов, приветствия, простые реакции, отсутствие сложных маркеров из памяти).
     * В JSON-запрос передаётся: `"reasoning_effort": "none"`, `"chat_template_kwargs": {"enable_thinking": false, "preserve_thinking": false}`, `max_tokens = 90`.
  2. **Глубокий режим (`Thoughtful / Low-Reasoning`):** активируется для длинных историй (`>= thinking_word_threshold` слов), эмоционально сложных сообщений, наличия открытых обязательств (`Commitment`), цитирования сложных прошлых реплик или насыщенного контекста из `Hindsight`/`Qdrant`.
     * В JSON-запрос передаётся: `"reasoning_effort": "low"`, `"reasoning_budget": 120`, `"chat_template_kwargs": {"enable_thinking": true, "preserve_thinking": true}`, `max_tokens = 220` (120 на мысли + до 100 на ответ).
* **Обработка цитат (`Reply`), разделителей дат и стикеров при сборке контекста для LLM:**
  * Диалог остаётся единой линейной лентой (без ветвления `fork conversation`), чтобы не ломать хронологию и префиксный KV-кэш (`--cache-prompt`).
  * Если входящее сообщение пользователя содержит `reply_to_message_id`, `persona-core` извлекает исходное сообщение из `messages` (обрезая до 140 символов, предварительно пропустив через `Input Guard`) и форматирует реплику пользователя:
    ```text
    [Ответ на сообщение (Девушка | Пользователь): «У тебя как начало недели?»]
    😊 хорошо
    ```
  * Стикеры и медиареакции передаются текстовым маркером: `[Отправлен стикер: 🤗]`.
* **Скользящее окно `reasoning_trace` в истории `messages`:**
  * Поле `message.reasoning_content` сохраняется в колонку `reasoning_trace` таблицы `messages` (SQLite WAL).
  * При сборке массива `messages` для следующего запроса `reasoning_content` передаётся **только для последних `preserve_thinking_window` (1–2) ходов ассистента** (и только если текущий запрос идёт в режиме `Low-Reasoning`). Для всех более старых сообщений `reasoning_content` очищается (`None`).
* **Параметры сэмплирования:** `temperature = 0.85`, `top_p = 0.95`, `top_k = 64`, `min_p = 0.00`, `dry_multiplier = 0.8`.
* **Постобработка ответа (`Output Guard`: `thought_fallback`, `prompt_leak_check`, `dlp_sanitize`, `bubble_splitter`, `gender_guard`):**
  1. **Защита от утечки и обрыва `<|channel>thought` (`thought_fallback`):** удалять любые технические теги (`<|channel>...<channel|>`, `<turn|>`, а также незакрытые блоки `<|channel>thought...`), ремарки в звёздочках `*...*` и обращение к пользователю от третьего лица. Если в режиме `Low-Reasoning` модель исчерпала лимит токенов и после очистки тегов финальный текст оказался пустым, `persona-core` автоматически выполняет мгновенный фолбэк-запрос с `"reasoning_effort": "none"`.
  2. **Анти-утечка системного промпта и DLP (`prompt_leak_check` & `dlp_sanitize`):** проверка ответа на совпадение с фрагментами `persona_system.md`, служебными плейсхолдерами (`{{gender_instruction}}`, `[Контекст из памяти]`), внутренними IP/портами (`127.0.0.1`, `192.168.*`, `11440..11442`, `8888`, `8081`, `6333`), путями ФС и посторонними ссылками. При обнаружении утечки — блокировка ответа и перегенерация.
  3. **Умная разбивка и склейка (`bubble_splitter`):**
     * По умолчанию ответ отправляется **одним** сообщением (`Vec<OutgoingBubble>` длиной 1).
     * Если модель вставила разделитель `||`, проверяется длина ответа: если суммарная длина ответа **меньше или равна 90 символов (или 18 слов)**, сегменты `||` **автоматически склеиваются обратно** в одно сообщение (замена `||` на пробел).
     * Если ответ длиннее порога (`> 90` символов или `> 18` слов), он разбивается по `||` на массив коротких сообщений с ограничением **максимум 2 бабла** (`truncate(2)`).
  4. **Контроль нейтральности (`gender_guard`):** если `detected_gender == Gender::Unknown`, проверять наличие прямых гендерных окончаний в адрес собеседника (*«пришёл/пришла»*, *«устал/устала»*, *«рад/рада тебя видеть»*, *«сам/сама»*) и при срабатывании выполнять 1 автоматическую перегенерацию в режиме `"reasoning_effort": "none"` с усиленным напоминанием о нейтральном роде.
  5. **Имитация набора текста:** вычислять задержку печати (`typing_delay_ms`) для каждого бабла: `clamp(char_count * 45ms + random(400..1100ms), 900ms, 5500ms)` и отдавать сообщения поочерёдно с отправкой события `typing` перед каждым баблом.

### 3.2. Долгосрочная память (`Hindsight` + `BGE-large` + `Qdrant`)
* **Параметры подключения в `[memory]`:**
  * `hindsight_host`: `"127.0.0.1"`, `hindsight_port`: `8888`
  * `hindsight_banks_endpoint`: `"/v1/default/banks"`
  * `bank_id`: `"social-chat"` (изолированный банк общения, не пересекающийся с техническим банком разработки `OMP`)
  * `bge_host`: `"127.0.0.1"`, `bge_port`: `8081`, `bge_embeddings_endpoint`: `"/v1/embeddings"`
  * `qdrant_host`: `"127.0.0.1"`, `qdrant_port`: `6333` (HTTP) / `6334` (gRPC), `qdrant_collection`: `"social_chat_episodes"`
* **Автоматическая инициализация коллекции Qdrant при старте (`ensure_qdrant_collection`):**
  * При запуске сервис проверяет наличие коллекции `social_chat_episodes` (`GET /collections/social_chat_episodes`). Если коллекция отсутствует (`404`), программа автоматически создаёт её (`PUT /collections/social_chat_episodes`) со следующим профилем под 128 ГБ DDR4 + NVMe SSD:
    ```json
    {
      "vectors": {
        "size": 1024,
        "distance": "Cosine",
        "on_disk": true
      },
      "quantization_config": {
        "scalar": {
          "type": "int8",
          "quantile": 0.99,
          "always_ram": true
        }
      },
      "hnsw_config": {
        "m": 16,
        "ef_construct": 128,
        "full_scan_threshold": 10000,
        "on_disk": false
      },
      "optimizers_config": {
        "deleted_threshold": 0.2,
        "vacuum_min_vector_number": 1000,
        "default_segment_number": 4,
        "memmap_threshold": 20000
      },
      "on_disk_payload": true
    }
    ```
  * Регистрируются обязательные **payload-индексы** (`PUT /collections/social_chat_episodes/index`):
    * `person_id` (`"keyword"`) — сквозной канонический идентификатор личности (объединяет `web` и `telegram` аккаунты одного человека).
    * `user_id` (`"keyword"`) — идентификатор канального профиля.
    * `channel` (`"keyword"`) — для фильтрации по каналу (`"web"` | `"telegram"`).
    * `created_at_ts` (`"integer"`) — для быстрой фильтрации по временным диапазонам.
  * При семантическом поиске (`POST /collections/social_chat_episodes/points/search`) всегда передаётся строгий `filter` по `must: [{"key": "person_id", "match": {"value": "<canonical_person_uuid>"}}]` и параметры квантизации с пересортировкой:
    ```json
    "params": {
      "hnsw_ef": 64,
      "exact": false,
      "quantization": {
        "ignore": false,
        "rescore": true,
        "oversampling": 2.0
      }
    }
    ```
* **Автоматическая инициализация банка Hindsight и самонаполнение (Boot & Sync Pipeline):**
  1. **Проверка при старте (`ensure_memory_bank`):** сервис запрашивает банк у `Hindsight` (`GET /v1/default/banks/{bank_id}`). Если банк `social-chat` отсутствует (`404`), программа создаёт его (`PUT/POST`) с конфигурацией под русский язык (`native` BM25 `russian` + `bge-large-en-v1.5-f16.gguf`, `dim = 1024`).
  2. **Восстановление из истории (Self-Healing Backfill):** Если банк `social-chat` пуст, а в локальной базе SQLite есть несинхронизированные чистые диалоги (`hindsight_synced = 0` и `trust_score >= 70`), фоновый воркер пакетами по 10 реплик отправляет их в `Hindsight` (`/retain`) и индексирует в `Qdrant`.
  3. **Цикл работы в живом диалоге (без вызова инструментов самой Gemma):**
     * **До ответа (`Polyphonic Recall`):** на каждое входящее сообщение `persona-core` запускает параллельный сбор контекста по четырём каналам (`vector` в Qdrant, `graph/facts` в Hindsight, `typed_sql` в SQLite WAL и `temporal` при наличии временных маркеров) со строгой изоляцией по `person_id`.
     * **Сборка промпта (оптимизирована под префиксный KV-кэш `--cache-prompt`):** статический корпус правил `prompts/persona_system.md` остаётся неизменным в начале промпта, а динамические переменные подставляются в блок `## Текущая обстановка` в самом конце шаблона:
       * `{{gender_instruction}}` — инструкция по полу собеседника;
       * `{{current_time}}` — кэшированное локальное время;
       * `{{memory_context}}` — объединённая выжимка фактов из `Hindsight`, `Qdrant` и `SQLite WAL`.
     * **После ответа (`Async Retain` с Memory Write Guard):** через неблокирующий канал `tokio::sync::mpsc` реплика пользователя и ответ девушки отправляются в `Hindsight` (`/retain`) и `Qdrant` **только при `trust_score >= 70` и успешном прохождении `Input/Output Guard`** (защита от отравления памяти).

#### 3.2.1. Форматирование и кэширование времени (`{{current_time}}`)
* **Конфигурация в `[persona]` (`config.toml`):**
  * `timezone`: `"Asia/Yekaterinburg"` (IANA-идентификатор таймзоны, `chrono_tz::Tz`).
  * `location_label`: `"Екатеринбург"`.
  * `time_cache_bucket_minutes`: `10` (шаг округления времени вниз до кратного интервала).
* **Правило вычисления (`time_context.rs`):**
  1. Текущее время округляется **вниз** до ближайшего кратного `time_cache_bucket_minutes` (например, `13:17:42` → `13:10`).
  2. Вычисляется время суток на русском языке (`00:00..=04:59` → `"ночь"`, `05:00..=11:59` → `"утро"`, `12:00..=17:59` → `"день"`, `18:00..=23:59` → `"вечер"`).
  3. Итоговая строка для плейсхолдера `{{current_time}}`:
     `понедельник, 30 ноября 2026 г., 13:10 (день, Екатеринбург, UTC+5)`.

---

## 4. Сквозная идентификация (`Web -> Telegram`), умная память и детектор пола (`persona-core`)

### 4.1. Сквозное связывание профилей и Pattern Matching (`identity_linker.rs`)
Двухуровневая модель субъекта (`persons` — каноническая личность, `users` — канальные аккаунты `web` и `telegram`) и трёхуровневый движок связывания (`IdentityLinker`):
1. **Уровень 1 — Детерминированный Invite / Deep-Link Token (`confidence = 1.0`):**
   * В веб-интерфейсе чата генерируется одноразовый криптографический код привязки (`link_code`, формат `TG-XXXX-XXXX`, TTL 24 часа, таблица `identity_links`).
   * При получении этого кода в Telegram через `persona-tg` аккаунты объединяются мгновенно.
2. **Уровень 2 — Явные идентификаторы в диалоге (`confidence = 0.98`):**
   * Совпадение оставленного в веб-чате `@username` или телефона (`contact:telegram` в `memory_items`) с профилем в Telegram.
3. **Уровень 3 — Вероятностный Pattern Matching (`Soft Entity Resolution`, с защитой от захвата личности):**
   * При первом контакте нового `tg_user_id` без кода и без совпадения `@username` выполняется скоринг по недавним веб-сессиям (векторное сходство в Qdrant + пересечение сущностей в `memory_items` + согласованность пола и стиля).
   * **Защитный инвариант от перехвата чужого профиля:** автоматическое слияние без криптографического кода разрешается только при очень высоком пороге (`match_score >= 0.92`) и отсутствии конкурирующих кандидатов с близким скором. В диапазоне `0.65 <= match_score < 0.92` используется исключительно режим «мягкого уточнения» без раскрытия фактов из веб-сессии до подтверждения пользователем.
4. **Механизм слияния профилей (`merge_person_records`):**
   * Перепривязка `messages`, `memory_items`, точек в `Qdrant` (`person_id`) и фактов в `Hindsight` к единому `canonical_person_id`.

### 4.2. Естественное определение пола собеседника (`gender_detector.rs`)
* Детектор **полностью игнорирует** `display_name`, `username` и аватарку пользователя.
* Морфологический анализатор маркеров первого лица в русском языке (`-ла`/`-лась` → `Female`, прошедшее время без `-а` → `Male`, краткие прилагательные/местоимения).
* При `gender_confidence >= 0.85` обновляется `persons.detected_gender` и факт сохраняется в `Hindsight`. Пока `detected_gender == unknown`, действует строгий запрет на гендерные окончания в адрес собеседника.

### 4.3. Типы памяти, кривые Вейбулла (`weibull.rs`), доверие и временной поиск
* **Кривые затухания Вейбулла `W(t) = exp(-(t / eta)^k)`:**
  * `Profile` / `Relationship`: `k = 0.30, eta = 8760.0`
  * `Preference`: `k = 0.40, eta = 4380.0`
  * `Fact`: `k = 0.80, eta = 720.0`
  * `Event`: `k = 0.85, eta = 480.0`
  * `Context` / `Observation`: `k = 0.90, eta = 168.0`
  * `Commitment`: конечный автомат статусов `open` → `done` / `expired` / `cancelled`, максимальный приоритет до закрытия.
* **Шкала доверия (`VeracityWeight`) и битемпоральность (`Supersession`):**
  * `Stated = 1.0 > Inferred = 0.75 > Imported = 0.65 > Unknown = 0.40`.
  * При обновлении факта с тем же `subject_key` старая запись закрывается (`valid_until = now()`, `superseded_by = new_memory_id`).
* **Временной канал поиска (`Temporal Recall Lane`):**
  * Парсинг русских временных маркеров («вчера», «на прошлой неделе», «в прошлую пятницу», «утром») -> индексный запрос по `messages` и `memory_items` со строгим фильтром `WHERE person_id = ?`.

---

## 5. Хранилище диалогов: SQLite WAL + экспорт в JSONL
* **СУБД:** Встраиваемая **SQLite** в режиме **`WAL`** (`sqlx` с фичами `runtime-tokio`, `sqlite`, `migrate`, `chrono`, `uuid`).
* **Обязательные PRAGMA:** `journal_mode = WAL`, `synchronous = NORMAL`, `foreign_keys = ON`, `busy_timeout = 5000`, `cache_size = -65536`, `temp_store = MEMORY`.
* **Таблицы (`migrations/0001_init.sql`):** `persons`, `users`, `identity_links`, `sessions`, `messages` (с `reply_to_message_id`, `external_msg_id`, `reasoning_trace`, `reasoning_mode`), `memory_items`, `security_events`.
* **Экспорт в JSONL:** `persona-web export-jsonl --output ./exports/chat_dataset.jsonl [--only-clean] [--min-turns 4]`.

---

## 6. Веб-интерфейс в стиле Telegram (Лендинг знакомства + Персональный мессенджер)
Весь фронтенд встраивается в бинарник через `rust-embed` (без внешних CDN, шрифтов и трекеров):
1. **Экран 1 — Карточка знакомства (Landing View):** профиль девушки, статус «в сети», кнопка перехода в чат с фоновым решением PoW-задачи.
2. **Экран 2 — Персональный мессенджер в стиле Telegram:**
   * Шапка чата со статусом `в сети / печатает...` и кнопкой «Перейти в Telegram» (модальное окно с кодом `TG-XXXX-XXXX`).
   * Лента сообщений с разделителями дат, баблами, галочками доставки (`✓` / `✓✓`), полноценным механизмом `Reply` (плашка цитирования, прокрутка к исходному сообщению при клике, `reply_to_message_id` в WebSocket), панелью эмодзи/стикеров, буферизацией коротких сообщений (4 сек) и историей последних 50 сообщений (`GET /api/v1/history`).

---

## 7. Система антифрода и 9-уровневая защита от взлома (`persona-security`)
1. **Уровень 1 — Сетевой периметр и Headers Hardening:** строгий `Content-Security-Policy` (с `nonce`, без внешних источников), `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, лимит тела запроса `16 КБ` и длины сообщения `1000` символов.
2. **Уровень 2 — Криптографические сессии и защита Cookie:** `OsRng` (256 бит), хранение только `BLAKE3` хэша токена, `HttpOnly; Secure; SameSite=Strict; Path=/`, привязка к подсети `/24` (`/48` для IPv6) и `User-Agent`.
3. **Уровень 3 — Двойная CSRF-защита:** проверка `Origin`, `Referer`, `Sec-Fetch-Site: same-origin` и одноразового `X-CSRF-Token` (HMAC-SHA256).
4. **Уровень 4 — Proof-of-Work (SHA-256 Hashcash Challenge):** решение задачи в `WebWorker` перед выдачей гостевой сессии (`POST /api/v1/session/init`), динамическая сложность при `trust_score < 70`.
5. **Уровень 5 — Многоуровневый Rate Limiting (Token Bucket + GCRA):** лимиты на IP, подсеть `/24`, `session_id` и семафор очереди к `ai-gateway` (`tokio::sync::Semaphore`).
6. **Уровень 6 — Поведенческий антифрод:** тайминги ввода, скрытые honeypot-поля, динамический `trust_score` (`0..100`), tarpit при `< 40`, автобан при `< 15`.
7. **Уровень 7 — Двусторонний AI-файрвол (`Input Guard` + `Output Guard`):** нормализация Unicode (NFC, удаление zero-width/BiDi), вырезание спецтокенов шаблона Gemma/ChatML (включая цитаты `Reply`), детектор Base64-обфускации, семантическая проверка на джейлбрейк через `BGE-large` (`:8081`), защита от утечки системного промпта и внутренних адресов на выходе.
8. **Уровень 8 — Защита БД, XSS и DoS на память:** 100% параметризованные запросы `sqlx`, рендеринг текста через `textContent` на клиенте, очистка невалидного UTF-8.
9. **Уровень 9 — Изоляция процесса (`systemd` Sandboxing) и WORM-аудит:** запуск от отдельного системного пользователя `persona`, `ProtectSystem=strict`, `ProtectHome=yes`, `NoNewPrivileges=yes`, `PrivateTmp=yes`, `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX` и неизменяемый журнал инцидентов в `security_events`.

---

## 8. Архитектурный задел для Telegram Userbot (`crates/persona-tg`)
* Единый трейт **`ChatOrchestrator`** в `persona-core` со структурами `IncomingTurn` (`channel`, `external_user_id`, `tg_username`, `display_name`, `external_msg_id`, `reply_to_external_id`, `text`, `timestamp`) и `OutgoingBubble` (`text`, `reply_to_message_id`, `typing_duration`).
* Крейт `persona-tg` (бинарник `persona-tg-bot`) под `Lonami/grammers` (`grammers-client`, `grammers-session` с SQLite-хранилищем, `grammers-mtsender`, `grammers-tl-types`) с модулями `debouncer.rs` (5–8 сек) и `humanizer.rs` (`typing()`, маппинг `Reply`, ночной режим сна и вызов `IdentityLinker`).

---

## 9. Порядок реализации для агента (`Qwen 3.8 Flash Next`)
1. **Этап 1 (Каркас и конфигурация):** Создать workspace, добавить актуальные крейты через `cargo add`, создать `config.example.toml`, `LICENSE` (`AGPL-3.0`) и `prompts/persona_system.md`.
2. **Этап 2 (Ядро памяти, сквозная идентификация, Reply, пол, время, клиент `ai-gateway` и `Output Guard` — `persona-core`):** Реализовать SQLite WAL пул + миграции, экспорт в JSONL, `identity_linker.rs`, `time_context.rs`, `gender_detector.rs`, типизированную память (`weibull.rs`, `Commitment`, `Supersession`, `Temporal Recall`), клиент `ai-gateway` (`127.0.0.1:11440`) с форматированием цитат, гибридным маршрутизатором (`none` / `low` + `reasoning_budget` + скользящее окно `reasoning_trace`), `Output Guard` (`thought_fallback`, `prompt_leak_check`, `dlp_sanitize`, `bubble_splitter`, `gender_guard`), клиенты `Hindsight` (`:8888`, банк `social-chat`), `BGE-large` (`:8081`) и `Qdrant` (`:6333`, индексация по `person_id`) с Memory Write Guard.
3. **Этап 3 (9-уровневая защита и `Input Guard` — `persona-security`):** Реализовать `input_guard.rs` (Unicode NFC, anti-Base64, спецтокены, BGE-классификатор инъекций), PoW-челленджер, сессии/cookies, CSRF/Origin guard, rate-limiter и `trust_score`.
4. **Этап 4 (Веб-сервер и UI в стиле Telegram — `persona-web`):** Реализовать эндпоинты (`/`, `/api/v1/session/init`, `/api/v1/history`, `/api/v1/tg-link`, `/ws/chat`, `/health`) и встроенный интерфейс в стиле Telegram (с поддержкой `Reply`, цитат, стикеров/эмодзи и перехода в Telegram).
5. **Этап 5 (Каркас Telegram — `persona-tg` и Red-Team тестирование):** Создать компилируемый каркас адаптера под `grammers`, написать набор unit/Red-Team тестов (на обход инъекций, Base64, утечку промпта и изоляцию `person_id`), прогнать `cargo check --workspace` и `cargo test --workspace`.
