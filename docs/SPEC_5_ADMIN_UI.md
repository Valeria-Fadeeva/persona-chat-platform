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
   - Добавить поле `pub birth_date: Option<String>` в структуру `ContactCard` и в запросы `get_or_build_contact_card` / `upsert_contact_card`.
   - В `render_vcard(card)` при наличии непустого `birth_date` (например, `1995-04-12` или `--04-12`) формировать строку vCard 4.0:
     - `BDAY:19950412` (или `BDAY:--0412` при отсутствии года).
2. **Список собеседников и подписные фиды:**
   - Добавить функцию `list_all_contacts_with_modes(pool)` для получения списка всех персон (`persons` + `contact_cards` + канальные аккаунты `users` с `tg_username` и `external_id`).
   - Добавить генераторы общего календаря `render_ics_feed(events: &[CalendarEvent]) -> String` и адресной книги `render_vcf_bundle(cards: &[ContactCard]) -> String` для подписки на мобильных устройствах (iOS / iCloud / DAVx⁵ / Google Calendar).
3. **CRUD для колеса сфер и задач:**
   - Реализовать операции `list_wheel_domains`, `create_wheel_domain`, `update_wheel_domain`, `delete_wheel_domain`.
   - Реализовать операции `list_life_tasks`, `create_life_task`, `update_life_task`, `delete_life_task`.

---

## Часть 3. Закрытые REST API эндпоинты и маршруты (`crates/persona-web`)

1. **`GET /admin`**
   - Отдаёт встроенный `admin.html` с подстановкой `CSP_NONCE` (только через `require_owner_session`, иначе `404 Not Found`).
2. **`GET /dav/{token}/calendar.ics` и `GET /dav/{token}/contacts.vcf`**
   - Отдают единый подписной календарь (`Content-Type: text/calendar; charset=utf-8`) и адресную книгу (`Content-Type: text/vcard; charset=utf-8`) при совпадении `token` с `DAV_FEED_TOKEN`, иначе `404 Not Found`.
3. **`GET /api/v1/admin/contacts`**
   - Возвращает список всех собеседников: `person_id`, `canonical_name`, `full_name`, `birth_date`, `telegram_username`, `tg_external_id`, `phone`, `email`, `city`, `timezone`, `interests`, `notes`, `detected_gender`, `interaction_mode`, `manual_pause_until`, `last_seen_at`.
4. **`PUT /api/v1/admin/contacts/{person_id}`**
   - Обновляет персональные данные контакта и персоны:
     - поля `contact_cards`: `full_name`, `birth_date`, `telegram_username`, `phone`, `email`, `city`, `timezone`, `interests`, `notes`;
     - поля `persons`: `canonical_name` (синхронизируется с `full_name`), `detected_gender` (`unknown` | `male` | `female`), `interaction_mode` (`active` | `soft_hold` | `manual_pause` | `blocked`) и сброс/установка `manual_pause_until` (включая кнопку снятия активной паузы).
5. **`POST /api/v1/admin/import-tg`**
   - Принимает загрузку файла экспорта Telegram (`result.json` или `.jsonl`, лимит тела для этого маршрута увеличить до `32 МБ` через отдельный `DefaultBodyLimit::max(32 * 1024 * 1024)`), выбранный `mode` (`active` | `soft_hold`) и флаг `use_llm_filter: bool`.
   - Сохраняет во временный файл, вызывает `import_telegram_history_file(...)` и возвращает JSON-отчёт `ImportStats` (`person_id`, `imported_messages`, `skipped_duplicates`, `extracted_facts`).
6. **`GET /api/v1/admin/calendar` и `DELETE /api/v1/admin/calendar/{event_id}`**
   - Возвращает ссылки подписных фидов (`ics_feed_url`, `vcf_feed_url`) и список запланированных/сработавших событий `calendar_events` (с именем собеседника), а также позволяет отменить ожидающее событие (`status = 'cancelled'`).
   - Создание новых событий через `POST /api/v1/calendar/events` и скачивание `/vcard` / `/ics` также защитить проверкой `require_owner_session`.
7. **`GET /api/v1/admin/wheel`, `POST /api/v1/admin/wheel`, `PUT /api/v1/admin/wheel/{id}`, `DELETE /api/v1/admin/wheel/{id}`**
   - Управление пользовательским колесом сфер развития и компетенций.
8. **`GET /api/v1/admin/tasks`, `POST /api/v1/admin/tasks`, `PUT /api/v1/admin/tasks/{id}`, `DELETE /api/v1/admin/tasks/{id}`**
   - Управление трекером задач.

---

## Часть 4. Интерфейс владельца (`crates/persona-web/assets/admin.html`, `admin.css`, `admin.js`)

Единая адаптивная страница `/admin` (удобная на десктопе и мобильных устройствах) с пятью вкладками:
1. **«Собеседники»:** поиск/фильтр по имени, `@username` и режиму (`Все`, `Active`, `Soft Hold`, `Manual Pause`, `Blocked`), быстрый переключатель `interaction_mode`, кнопка снятия ручной паузы и модальное окно редактирования всех полей карточки контакта (`full_name`, `birth_date`, `telegram_username`, `phone`, `email`, `city`, `timezone`, `detected_gender`, `interests`, `notes`) + скачивание `.vcf`.
2. **«Импорт TG»:** drag-and-drop загрузка `result.json` / `.jsonl`, выбор режима (`Active` / `Soft Hold`), чекбокс LLM-фильтрации фактов и вывод статистики импорта.
3. **«Календарь»:** блок копирования подписных ссылок `.ics` и `.vcf` для телефона, форма создания напоминания/события и список событий со скачиванием `.ics` и отменой.
4. **«Колесо сфер»:** визуализация баланса сфер (`current_score / target_score`), быстрое обновление оценки, добавление и удаление пользовательских направлений.
5. **«Задачи»:** трекер задач с привязкой к сфере развития, приоритетом, сроком и отметкой выполнения.

---

## Часть 5. Проверка
- Выполнить `cargo fmt --all -- --check`, `cargo test --workspace` и `cargo clippy --workspace --all-targets -- -D warnings`.
