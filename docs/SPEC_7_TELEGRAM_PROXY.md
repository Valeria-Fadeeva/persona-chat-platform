# Техспека №7: Каскадный резолвер подключений к Telegram (`Direct` -> `SOCKS5/MTProto` -> встроенный `TG WS Proxy` -> `VPN` -> `Tor`) и восстановление после обрывов

## 0. Инварианты проекта и безопасности
- Rust `edition = "2024"`, лицензия `AGPL-3.0-or-later`.
- Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде (`crates/*/src/**`).
- **Инвариант сетевых адресов (`AGENTS.md`):** цельные URL (`socks5://...`, `ws://...`) не хранятся в конфигурации. Задаются раздельные поля `host`, `port`, `endpoint`; секреты читаются только из `*_env`.
- Локальные мосты (`TG WS Proxy`) слушают только `127.0.0.1` и всегда используют эпемерный порт `127.0.0.1:0`.
- `persona-tg` работает без `root`; системный VPN поднимается через `sudo -n systemctl start <unit>`, если задан `vpn_systemd_unit`.

---

## Часть 1. Архитектура каскадного резолвера (`crates/persona-tg/src/connector.rs`)

`resolve_telegram_transport(cfg: &TelegramProxyConfig) -> anyhow::Result<ActiveTelegramTransport>` вызывается перед каждым подключением в обоих контурах. Зонд — TCP к `149.154.167.51:443` с таймаутом `connect_timeout_ms` (минимум 500 мс).

`ActiveTelegramTransport` содержит `label: &'static str`, `proxy_uri: Option<String>` и `bridge: Option<WsBridgeHandle>`. `Drop` останавливает локальный мост.

При `mode = "auto_cascade"` проверяются шаги в порядке:

1. **Direct** — прямой TCP-зонд; результат `label = "direct"`, `proxy_uri = None`.
2. **SOCKS5 / MTProto** — сначала `host:port` из конфига (с авторизацией, если заданы `username` и `password_env`), затем порты из `scan_socks5_ports` на `127.0.0.1`. Для настроенного прокси URI строится `TelegramProxyConfig::socks5_uri()`; для найденных локальных портов — `socks5://127.0.0.1:<port>`.
3. **Встроенный TG WS Proxy** — `start_local_ws_bridge(endpoint)` поднимает SOCKS5 на `127.0.0.1:0` и туннелирует подключения к DC 1..5 Telegram через `wss://kws{1..5}.web.telegram.org{endpoint}`. При успехе транспорт удерживает `WsBridgeHandle`.
4. **Системный VPN** — если задан `vpn_systemd_unit`, выполняется `systemctl is-active`, при необходимости `sudo -n systemctl start`, повторный зонд direct и socks5.
5. **Tor** — при `allow_tor_fallback = true` перебираются `tor_ports`, используется `socks5://127.0.0.1:<port>` с предупреждением в лог.

Явные режимы `direct`, `socks5`, `ws_proxy`, `tor` выполняют только соответствующий шаг и не переходят к следующим.

Фактические сигнатуры конфигурации:

```rust
pub fn resolve_password(&self) -> Option<String>;      // имя переменной из password_env, значение не логируется
pub fn socks5_uri(&self) -> CoreResult<String>;        // socks5://[user[:pass]@]host:port
pub fn validate(&self) -> CoreResult<()>;              // вызывается из AppConfig::validate()
```

`validate()` проверяет: `host` без схемы/порта/пробелов, `port > 0`, `endpoint` начинается с `/` и не содержит `?`, `connect_timeout_ms > 0`, `request_timeout_secs > 0`, `max_fast_reconnect_attempts > 0`, `offline_retry_interval_secs >= 60`, ненулевые порты в `scan_socks5_ports`/`tor_ports`, непустой `vpn_systemd_unit` и наличие `username` при заданном `password_env`.

---

## Часть 2. Политика обрывов, таймаутов и реконнекта

Оба контура обёрнуты в одну функцию:

```rust
pub async fn reconnect_loop<F, Fut>(
    cfg: &TelegramProxyConfig,
    label: &str,
    mut run_session: F,
) -> anyhow::Result<()>
where
    F: FnMut(ActiveTelegramTransport) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>;
```

Каждая итерация заново вызывает `resolve_telegram_transport`. После успешного резолва `attempt` сбрасывается в `0`; ошибка сессии логируется, и цикл уходит в `sleep(next_reconnect_delay(...))`.

Фактический бэкофф (`connector::next_reconnect_delay`) при значениях по умолчанию (`max_fast_reconnect_attempts = 5`, `offline_retry_interval_secs = 1800`):

| attempt | задержка |
| --- | --- |
| 0 | 5 с |
| 1 | 10 с |
| 2 | 20 с |
| 3 | 40 с |
| 4 | 80 с |
| >= 5 | 1800 с |

Формула: `5 * 2^min(attempt, 5)` с ограничением сверху 120 с для быстрых попыток; после превышения `max_fast_reconnect_attempts` возвращается `offline_retry_interval_secs` (минимум 60 с).

Сеансы завершаются ошибкой и запускают новый каскад при:
- ошибке `updates.next()` в MTProto или таймауте `is_authorized` / `stream_updates`;
- трёх подряд неудачных `dispatch_due` в MTProto или Bot API;
- ошибке/таймауте `getUpdates` в Bot API.

Все сетевые вызовы отправки и чтения истории оборачиваются в `tokio::time::timeout(request_timeout_secs)`; `FLOOD_WAIT` выдерживает подсказанное Telegram время.

Очередь отложенных ответов: `defer_message()` кладёт `PendingTgMessage` в `PendingPayloads`/`telegram_chats`, `take_deferred()` + `telegram_state::due_pending_chats()` возвращают его после истечения паузы. При ошибке отправки ответ не теряется и остаётся в отложенном состоянии до следующего тика.

---

## Часть 3. Ресинхронизация истории перед отложенным ответом

Перед генерацией/отправкой каждого отложенного ответа вызывается:

```rust
pub async fn catchup_and_reconcile(
    orchestrator: &ChatOrchestrator,
    pending: &PendingTgMessage,
    fresh: Vec<CatchupMessage>,
) -> anyhow::Result<CatchupOutcome>
```

`CatchupOutcome` содержит `new_texts: Vec<String>`, `owner_took_over: bool`, `reply_to_external_id: Option<i64>`, `last_external_msg_id: Option<i64>`.

Источники свежей истории:
- **MTProto** — `fetch_catchup(cfg, client, peer_ref, pending, sent_msg_ids, request_timeout)`: `client.iter_messages(peer_ref).limit(50)`, пропуск сообщений с `id <= pending.external_msg_id` и собственных `sent_msg_ids`.
- **Bot API** — `fetch_catchup(bot, pending, request_timeout)`: `bot.get_updates().offset(0).timeout(0)` без сдвига `offset`, фильтр по `chat_id` и `id > pending.external_msg_id`.

`catchup_and_reconcile` фильтрует пустые/старые реплики, сортирует и дедуплицирует их по `external_msg_id`, затем:
- реплики владелицы (`from_owner`) идут через `record_owner_override(...)` и ставят `ManualPause`; если хотя бы одна сохранена, `owner_took_over = true`;
- остальные реплики пишутся в `messages` через `get_or_create_user` + `insert_message` с параметризованным SQL;
- `new_texts` добавляются к `batch.combined_text`, `reply_to_external_id` и `last_external_msg_id` выставляются по последней новой реплике.

Если `owner_took_over == true`, отложенный ответ не отправляется. Иначе `generate_telegram_reply` формирует баблы; при `[[NO_REPLY]]` список баблов пуст, `deliver_reply` фиксирует осознанное молчание через `note_sent_reply`. При наличии баблов первая отправка получает `reply_to` из `batch.reply_to_external_id` (`InputMessage::reply_to` в MTProto, `ReplyParameters::new(MessageId)` в Bot API).

---

## Часть 4. Конфигурация (`crates/persona-core/src/config.rs`, `config.example.toml`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramProxyMode {
    #[default]
    AutoCascade,
    Direct,
    Socks5,
    WsProxy,
    Tor,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct TelegramProxyConfig {
    pub mode: TelegramProxyMode,
    pub host: String,
    pub port: u16,
    pub endpoint: String,
    pub username: Option<String>,
    pub password_env: Option<String>,
    pub connect_timeout_ms: u64,
    pub request_timeout_secs: u64,
    pub max_fast_reconnect_attempts: u32,
    pub offline_retry_interval_secs: u64,
    pub scan_socks5_ports: Vec<u16>,
    pub tor_ports: Vec<u16>,
    pub allow_tor_fallback: bool,
    pub vpn_systemd_unit: Option<String>,
    pub apply_to_bot_api: bool,
}
```

`Default`: `AutoCascade`, `127.0.0.1:1080`, `/apiws`, `2500` мс, `20` с, `5` быстрых попыток, `1800` с оффлайн-интервала, `scan_socks5_ports = [1080, 10808, 2080, 7890]`, `tor_ports = [9050, 9150]`, `allow_tor_fallback = true`, `apply_to_bot_api = true`, остальные поля `None`.

### Эталонный блок в `config.example.toml`

```toml
[telegram.proxy]
mode = "auto_cascade"
host = "127.0.0.1"
port = 1080
endpoint = "/apiws"
# username = ""
# password_env = "TELEGRAM_PROXY_PASSWORD"
connect_timeout_ms = 2500
request_timeout_secs = 20
max_fast_reconnect_attempts = 5
offline_retry_interval_secs = 1800
scan_socks5_ports = [1080, 10808, 2080, 7890]
tor_ports = [9050, 9150]
allow_tor_fallback = true
# vpn_systemd_unit = "amnezia-socks.service"
apply_to_bot_api = true
```

MTProto использует `ConnectionParams { proxy_url: transport.proxy_uri.clone(), ..ConnectionParams::default() }` из `grammers-mtsender` и `SenderPool::with_configuration`. Bot API при `apply_to_bot_api = true` и ненулевом `proxy_uri` создаёт `reqwest::Client` с `reqwest::Proxy::all(uri)` и передаёт его через `Bot::with_client(token, client)`.

---

## Часть 5. Тесты и проверка

Реально существующие тесты:
- `persona-core`: `telegram_proxy_defaults_and_example`, `telegram_proxy_uri_includes_credentials_from_env`, `telegram_proxy_validation_rejects_bad_values`.
- `persona-tg::connector`: `computes_exponential_then_30_min_backoff` (проверяет 5/10/20 с и 1800 с).
- `persona-tg::ws_bridge`: `maps_telegram_dc_subnets_accurately` (DC 1..5 и отказ для постороннего IP).

Финальный прогон: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

### Not done
- Нет отдельного unit-теста на `catchup_and_reconcile` и маппинг `reply_to_message_id` в обоих контурах: проверка выполняется только компиляцией и существующими тестами смежных модулей.
- Нет integration-теста с живым Telegram: каскад проверяется на уровне резолвера и DC-маппинга, без реального подключения к сетям Telegram.
