# Fix Log (SPEC_9): Обновление потока MTProto по таймауту (15s catch_up) и фильтр ботов

## Симптом
- Входящие личные сообщения не попадали в `updates.next()` без исходящих действий или рестарта сервиса, если параллельно был открыт другой клиент Telegram на этом же аккаунте (сервер не присылал push для второстепенной сессии, а вызов `updates::GetState` через `client.invoke` шёл в обход `MessageBox`).
- Рассылки от Telegram-ботов (у которых `PeerKind::User`, но `user.is_bot() == true`) попадали в `tg_message_queue` и получали ответы.

## Причина
- В `grammers-client` начальный вызов `updates.getDifference` выполняется внутри `client.stream_updates(..., UpdatesConfiguration { catch_up: true })` при инициализации потока.
- В `handle_update` отсутствовала проверка `user.is_bot()`, из-за чего сервисные/рекламные боты считались обычными собеседниками.

## Решение
- В `crates/persona-tg/src/mtproto.rs` ожидание `updates.next()` обёрнуто в `tokio::time::timeout(Duration::from_secs(15), ...)`: при отсутствии обновлений в течение 15 секунд сессия сохраняет `pts` (`updates.sync_update_state().await`) и возвращает `Ok(())` в `reconnect_loop`, который пересоздаёт `SenderPool` с `catch_up: true` (`updates.getDifference`).
- В `handle_update` добавлена проверка `if user.is_bot() { return Ok(()); }`, исключающая попадание сообщений от ботов в `tg_message_queue`.

## Проверка
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace -- --quiet`
- Тест доставки входящего личного сообщения при параллельно открытом втором клиенте Telegram без ручного перезапуска сервиса.
