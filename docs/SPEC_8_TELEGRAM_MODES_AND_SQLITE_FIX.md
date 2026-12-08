# Техспека №8: Независимое управление контурами Telegram (`userbot_enabled`, `bot_api_enabled`) и устранение конфликта инициализации SQLite (`libsql` + `sqlx`)

## 0. Инварианты проекта и безопасности
- Rust `edition = "2024"`, лицензия `AGPL-3.0-or-later`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде (`crates/*/src/**`).
- Запрещено вручную править версии зависимостей в `Cargo.toml` — только через `cargo add` / `cargo update`.
- Конфигурация сохраняет обратную совместимость с существующими файлами `config.toml` без этих двух новых флагов.

---

## Часть 1. Раздельное управление контурами в `crates/persona-core/src/config.rs` и `config.example.toml`

### 1.1. Новые поля в `TelegramConfig`
Сохранить все существующие типы полей `TelegramConfig` (`session_db_path: String`, `sleep_start_hour: u32`, `sleep_end_hour: u32`, `Option<String>` для `*_env`) и добавить два булевых переключателя с дефолтами:

```rust
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramConfig {
    pub enabled: bool,
    /// Включить контур MTProto Userbot (grammers)
    #[serde(default = "default_true")]
    pub userbot_enabled: bool,
    /// Включить контур Bot API (teloxide)
    #[serde(default)]
    pub bot_api_enabled: bool,
    pub session_db_path: String,
    pub debounce_min_secs: u64,
    pub debounce_max_secs: u64,
    pub sleep_start_hour: u32,
    pub sleep_end_hour: u32,
    #[serde(default)]
    pub bot_token_env: Option<String>,
    #[serde(default)]
    pub api_id_env: Option<String>,
    #[serde(default)]
    pub api_hash_env: Option<String>,
    #[serde(default)]
    pub phone_env: Option<String>,
    #[serde(default = "default_manual_pause_secs")]
    pub manual_pause_secs: u64,
    #[serde(default)]
    pub proxy: TelegramProxyConfig,
}
```

### 1.2. Обновлённая валидация при `telegram.enabled == true`
В `AppConfig::validate()` при `self.telegram.enabled == true`:
1. Проверить, что включён хотя бы один из контуров (`self.telegram.userbot_enabled || self.telegram.bot_api_enabled`), иначе вернуть ошибку:
   - `"telegram.enabled = true, но отключены оба контура (userbot_enabled = false и bot_api_enabled = false)"`.
2. Если `self.telegram.userbot_enabled == true`:
   - проверить, что `self.telegram.session_db_path.trim()` не пустой.
3. При выключенном `bot_api_enabled` (`false`) наличие `bot_token_env` не требуется; при выключенном `userbot_enabled` (`false`) наличие `api_id_env`, `api_hash_env`, `phone_env` не требуется.
4. Вызвать `self.telegram.proxy.validate()`.

### 1.3. Эталонный блок в `config.example.toml`
Добавить `userbot_enabled = true` и `bot_api_enabled = false` сразу после `enabled = false` в секции `[telegram]`.

### 1.4. Поддержка облачного пароля 2FA (`password_2fa_env`)
- В `TelegramConfig` (`crates/persona-core/src/config.rs`) добавлено опциональное поле:
  ```rust
  #[serde(default)]
  pub password_2fa_env: Option<String>,
  ```
- В `config.example.toml` в секцию `[telegram]` добавлена строка `password_2fa_env = "TELEGRAM_2FA_PASSWORD"`.
- Сам облачный пароль 2FA хранится исключительно в переменной окружения `TELEGRAM_2FA_PASSWORD` (`secrets.env`) и не записывается в `config.toml` или логи.

---

## Часть 2. Устранение паники SQLite (`libsql-0.10.0` + `sqlx`) и запуск активных контуров в `crates/persona-tg`

### 2.1. Причина сбоя
- `init_sqlite_pool` (`sqlx`) при запуске конфигурирует глобальное состояние C-библиотеки `sqlite3` в многопоточный режим (`flags = 21`).
- Когда следом в `mtproto::run_userbot` вызывается `SqliteSession::open(&cfg.telegram.session_db_path)` (`grammers-session` -> `libsql-0.10.0`), `libsql` проверяет `assert_eq!(flags, 0)` и паникует (`assertion left == right failed: left: 21, right: 0`).

### 2.2. Изменения в `crates/persona-tg/src/main.rs` и `mtproto.rs`
1. **Раннее открытие `SqliteSession` до `init_sqlite_pool`:**
   - В `crates/persona-tg/src/main.rs` сразу после загрузки `AppConfig::load(&cli.config)` и проверки `if !cfg.telegram.enabled` — **строго до вызова `init_sqlite_pool(...)`**:
     - если `cfg.telegram.userbot_enabled == true`:
       - при наличии родительской директории у `Path::new(&cfg.telegram.session_db_path)` вызвать `tokio::fs::create_dir_all(parent).await`;
       - открыть `let preopened_session = Arc::new(SqliteSession::open(&cfg.telegram.session_db_path).await.context("ошибка открытия grammers-сессии")?);`;
     - иначе `preopened_session = None`.
   - Передать `session: Arc<SqliteSession>` параметром в `mtproto::run_userbot(...)` вместо повторного открытия `SqliteSession::open` внутри `run_userbot`.
   - В `mtproto::run_userbot_once` при входе в сессию использовать интерактивный вход через `request_login_code` / `sign_in` только если `bot_api_enabled == false` (или при отсутствии `bot_token_env`), чтобы `Userbot` входил строго как пользовательский аккаунт, а не как бот.
2. **Запуск только включённых контуров в `main.rs`:**
   - Запускать `bot_api::run_bot_api(...)` только если `cfg.telegram.bot_api_enabled == true`.
   - Запускать `mtproto::run_userbot(...)` только если `cfg.telegram.userbot_enabled == true`.
   - Ожидать завершения только тех задач (`JoinHandle`), которые были запущены.

### 2.3. Обработка двухэтапной аутентификации (2FA) при входе в Userbot (`crates/persona-tg/src/mtproto.rs`)
- При первичной авторизации в `run_userbot_once` после ввода одноразового кода (`client.sign_in(&login_token, code.trim())`):
  - если возвращается `Err(grammers_client::SignInError::PasswordRequired(password_token))`, извлекается секрет из `cfg.telegram.password_2fa_env` (`TelegramConfig::resolve_secret(..., "TELEGRAM_2FA_PASSWORD")`) и выполняется подтверждение через `client.check_password(password_token, password.as_bytes()).await`.

### 2.4. Периодическая синхронизация состояния обновлений (`pts`) и статус присутствия (`crates/persona-tg/src/mtproto.rs`)
- В основном цикле `tokio::select!` внутри `run_userbot_once` добавлен таймер (`15` секунд), который вызывает `updates.sync_update_state().await` и пингует профиль `client.get_me().await`, чтобы:
  - актуальный указатель `pts` регулярно сохранялся в `SqliteSession` и предотвращал повторное проигрывание старых сообщений при перезапуске сервиса;
  - сессия MTProto не переводилась сервером Telegram в спящий режим при наличии параллельного клиента.
- При старте доставки ответа (`deliver`) выполняется вызов `UpdateStatus { offline: false }` («в сети») и `client.mark_as_read(peer_ref)` (отметка сообщения прочитанным до начала генерации LLM), а через `12` секунд после отправки последнего пузыря статус переводится обратно в `UpdateStatus { offline: true }`.

### 2.5. Кросс-канальная синхронизация истории в веб-интерфейсе (`crates/persona-web/assets/app.js`)
- В `app.js` добавлена фоновая проверка свежих сообщений (`syncNewMessages`, интервал `4000` мс при активной вкладке и отсутствии неподтверждённых пузырей), подгружающая новые реплики из `/api/v1/history` по `id` без перезагрузки страницы.

---

## Часть 3. Тесты и проверка
1. **Unit-тесты в `crates/persona-core/src/config.rs`:**
   - Проверка `telegram.enabled = true` при `userbot_enabled = true, bot_api_enabled = false` (без `bot_token_env`).
   - Проверка `telegram.enabled = true` при `userbot_enabled = false, bot_api_enabled = true` (без `phone_env`).
   - Проверка ошибки валидации, когда `telegram.enabled = true`, но оба флага (`userbot_enabled` и `bot_api_enabled`) установлены в `false`.
2. **Финальная проверка всего workspace:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
