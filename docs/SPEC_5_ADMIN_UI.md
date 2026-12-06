# Техспека №5: Встроенная панель владельца `/admin` в `persona-web`

## 0. Инварианты безопасности и проекта
- Rust `edition = "2024"`, лицензия `AGPL-3.0-or-later`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде.
- Внешние адреса задаются раздельно через `host`, `port` и `endpoint`; секреты и токены передаются строго через переменные окружения (`*_env`).
- **Стелс-доступ к `/admin` и `/api/v1/admin/*`:**
  - Все административные маршруты используют общий хелпер авторизации `require_owner_session(&st, peer, &headers)`.
  - Если `config.owner.canonical_person_id` пустой или `sess.person_id != config.owner.canonical_person_id` — сервер возвращает **`404 Not Found`** (не `401` и не `403`, чтобы не раскрывать наличие панели управления в публичном контуре).
  - Все изменяющие запросы (`POST`, `PUT`, `DELETE`) дополнительно проверяют заголовок `Origin` и `X-CSRF-Token`.
- **Подписные фиды календаря и контактов (`/dav/{dav_token}/calendar.ics` и `/dav/{dav_token}/contacts.vcf`):**
  - Токен `dav_token` задаётся через переменную окружения `DAV_FEED_TOKEN` (или генерируется при старте, если переменная не задана). При несовпадении токена возвращается `404 Not Found`.
- Встроенная статика (`admin.html`, `admin.css`, `admin.js`) упаковывается через существующий `EmbeddedAssets` (`rust-embed`) без внешних CDN и тяжелых JS-фреймворков, с генерацией уникального `CSP_NONCE`.

---

## Часть 1. Миграция базы данных (`migrations/0004_admin_and_wheel.sql`)

### 1.1. Расширение карточки контакта
- Добавить в таблицу `contact_cards` колонку даты рождения:
  - `birth_date TEXT` (формат `YYYY-MM-DD` или `--MM-DD` по RFC 6350).

### 1.2. Колесо жизненных сфер и компетенций (`life_wheel_domains`)
- Создать таблицу `life_wheel_domains`:
  - `id TEXT PRIMARY KEY NOT NULL`
  - `slug TEXT NOT NULL UNIQUE`
  - `title TEXT NOT NULL`
  - `current_score INTEGER NOT NULL DEFAULT 5 CHECK (current_score BETWEEN 1 AND 10)`
  - `target_score INTEGER NOT NULL DEFAULT 8 CHECK (target_score BETWEEN 1 AND 10)`
  - `focus_note TEXT`
  - `sort_order INTEGER NOT NULL DEFAULT 0`
  - `updated_at TEXT NOT NULL`
- Предзаполнить 6 универсальных базовых направлений (`career_income`, `health_wellness`, `fitness_mobility`, `skills_learning`, `finance_docs`, `digital_order`), которые владелец может свободно переименовывать, удалять или дополнять собственными сферами.

### 1.3. Трекер задач (`life_tasks`)
- Создать таблицу `life_tasks`:
  - `id TEXT PRIMARY KEY NOT NULL`
  - `domain_id TEXT REFERENCES life_wheel_domains(id) ON DELETE SET NULL`
  - `title TEXT NOT NULL`
  - `details TEXT`
  - `due_at INTEGER` (опциональный Unix timestamp срока)
  - `status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'in_progress', 'done', 'archived'))`
  - `priority INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 1 AND 3)`
  - `created_at TEXT NOT NULL`
  - `updated_at TEXT NOT NULL`
- Индекс `idx_life_tasks_status ON life_tasks(status, priority)`.

---

## Часть 2. Обновление ядра (`crates/persona-core/src/dav_export.rs`)

1. **Поле `birth_date` и vCard `BDAY`:**
   - `ContactCard::birth_date: Option<String>` участвует в `SELECT`/`INSERT` (`get_or_build_contact_card`, `upsert_contact_card`) и в полной замене карточки (`update_contact_card`, `null` очищает поле).
   - `normalize_birth_date(raw)` проверяет дату через `chrono::NaiveDate` и формирует `BDAY:YYYYMMDD` для `YYYY-MM-DD` либо `BDAY:--MMDD` для `--MM-DD`; невалидный формат строку `BDAY` не добавляет.
2. **Список собеседников и подписные фиды:**
   - `list_all_contacts_with_modes(pool) -> Vec<AdminContact>` объединяет `persons`, `contact_cards` и аккаунты `users` (`tg_username`, `external_id`, `last_seen_at`).
   - `list_all_contact_cards(pool, default_timezone)` и `list_calendar_events(pool)` подготавливают данные для фидов и панели.
   - `render_ics_feed(&[CalendarEvent])` и `render_vcf_bundle(&[ContactCard])` собирают один `VCALENDAR` / склеенные `VCARD` с общим `DTSTAMP` для подписки на мобильных устройствах.
3. **CRUD для колеса сфер и задач:**
   - `list_wheel_domains`, `create_wheel_domain`, `update_wheel_domain`, `delete_wheel_domain` (`WheelDomain`, `NewWheelDomain`); оценки проверяются на диапазон `1..=10`, слаг новых сфер — `custom-<uuid v7>`.
   - `list_life_tasks`, `create_life_task`, `update_life_task(pool, id, status)`, `delete_life_task`; приоритет проверяется на `1..=3`, статусы — `todo`, `in_progress`, `done`, `archived`.

---

## Часть 3. Закрытые REST API эндпоинты и маршруты (`crates/persona-web`)

Все маршруты этой части, кроме DAV-фидов, проходят через `require_owner_session`: пустой `owner.canonical_person_id`, отсутствующая/невалидная сессия или чужой `person_id` дают `404`. Все `POST`/`PUT`/`DELETE` дополнительно проверяют `Origin` и `X-CSRF-Token`.

1. **`GET /admin`** отдаёт встроенный `admin.html` с подстановкой `{{CSP_NONCE}}`. Стили и скрипт отдаются отдельными закрытыми маршрутами `GET /admin.css` и `GET /admin.js` (nonce из документа совпадает с CSP страницы). `GET /api/v1/me` возвращает `{ "person_id", "csrf_token" }` для инициализации UI.
2. **`GET /dav/{token}/calendar.ics` и `GET /dav/{token}/contacts.vcf`** отдают `render_ics_feed` / `render_vcf_bundle` с `Content-Type: text/calendar; charset=utf-8` и `text/vcard; charset=utf-8`. Токен берётся из `DAV_FEED_TOKEN` (или генерируется `Uuid::now_v7()` при старте) и хранится в `WebState`; несовпадение — `404`.
3. **`GET /api/v1/admin/contacts`** возвращает массив объектов с полями `person_id`, `canonical_name`, `full_name`, `birth_date`, `telegram_username`, `tg_external_id`, `phone`, `email`, `city`, `timezone`, `interests` (массив), `notes`, `detected_gender`, `interaction_mode`, `manual_pause_until`, `last_seen_at`.
4. **`PUT /api/v1/admin/contacts/{person_id}`** принимает частичный JSON: `full_name`, `birth_date`, `telegram_username`, `phone`, `email`, `city`, `timezone`, `detected_gender`, `interaction_mode`, `interests`, `notes` и `clear_pause: bool`. Переданный `null` очищает поле карточки; `canonical_name` синхронизируется с `full_name`. `detected_gender` — `unknown|male|female`, `interaction_mode` — `active|soft_hold|manual_pause|blocked`. Режим `manual_pause` устанавливает `manual_pause_until = now + 12ч`, остальные режимы сбрасывают его; `clear_pause: true` принудительно ставит `active` и снимает паузу. Некорректная дата рождения или значение перечисления — `400`.
5. **`POST /api/v1/admin/import-tg`** принимает JSON `{ "content": "<result.json | .jsonl>", "mode": "active" | "soft_hold", "use_llm_filter": bool }` (не multipart). Маршрут имеет собственный `DefaultBodyLimit::max(32 * 1024 * 1024)`. Содержимое пишется во временный `*.jsonl` в `std::env::temp_dir()`, удаляется в любом исходе и передаётся в `import_telegram_history_file(...)`; при `use_llm_filter = false` LLM и MemoryHub не передаются. Ответ — `ImportStats` (`person_id`, `imported_messages`, `skipped_duplicates`, `extracted_facts`).
6. **`GET /api/v1/admin/calendar`** возвращает `{ "ics_feed_url", "vcf_feed_url", "events": [...] }`; каждый event содержит поля `CalendarEvent` и `person_name`. `DELETE /api/v1/admin/calendar/{event_id}` выставляет `status = 'cancelled'` и отвечает `204`. Скачивание `/api/v1/contacts/{person_id}/vcard`, `/api/v1/calendar/{event_id}/ics` и `POST /api/v1/calendar/events` тоже защищены владельцем (на `POST` — ещё и Origin/CSRF).
7. **`GET/POST /api/v1/admin/wheel` и `PUT/DELETE /api/v1/admin/wheel/{id}`** управляют сферами; `POST`/`PUT` принимают `{ "title", "current_score", "target_score", "focus_note" }`.
8. **`GET/POST /api/v1/admin/tasks` и `PUT/DELETE /api/v1/admin/tasks/{id}`** управляют задачами; `POST` принимает `{ "title", "domain_id", "details", "due_at", "priority" }`, `PUT` — частичный `{ "status" }` (кнопка «Готово» отправляет `done`).

---

## Часть 4. Интерфейс владельца (`crates/persona-web/assets/admin.html`, `admin.css`, `admin.js`)

Единая адаптивная страница `/admin` (удобная на десктопе и мобильных устройствах) с пятью вкладками:
1. **«Собеседники»:** поиск/фильтр по имени, `@username` и режиму (`Все`, `Active`, `Soft Hold`, `Manual Pause`, `Blocked`), быстрый переключатель `interaction_mode`, кнопка снятия ручной паузы (`clear_pause: true`) и модальное окно редактирования всех полей карточки контакта (`full_name`, `birth_date`, `telegram_username`, `phone`, `email`, `city`, `timezone`, `detected_gender`, `interests`, `notes`) + скачивание `.vcf`.
2. **«Импорт TG»:** drag-and-drop загрузка `result.json` / `.jsonl`, выбор режима (`Active` / `Soft Hold`), чекбокс LLM-фильтрации фактов и вывод статистики импорта.
3. **«Календарь»:** блок копирования подписных ссылок `.ics` и `.vcf` для телефона, форма создания напоминания/события и список событий со скачиванием `.ics` и отменой.
4. **«Колесо сфер»:** визуализация баланса сфер (`current_score / target_score`), быстрое обновление оценки, добавление и удаление пользовательских направлений.
5. **«Задачи»:** трекер задач с привязкой к сфере развития, приоритетом, сроком и отметкой выполнения.

---

## Часть 5. Проверка

- Выполнить `cargo fmt --all -- --check`, `cargo test --workspace` и `cargo clippy --workspace --all-targets -- -D warnings`.
- Smoke-проверки: `/admin` без сессии → `404`; `/api/v1/admin/contacts` без сессии → `404`; `/dav/wrong/calendar.ics` → `404`; `/dav/<token>/calendar.ics` и `/contacts.vcf` → `200` с ожидаемыми `Content-Type`; `/api/v1/me` с сессией владельца возвращает `csrf_token`; загрузка `/admin` в браузере без JS-ошибок.
