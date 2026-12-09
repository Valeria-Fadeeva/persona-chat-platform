# Fix Log (SPEC_9): Фильтрация сообщений от ботов в MTProto (`user.is_bot()`)

## Симптом
- Рекламные и сервисные боты Telegram (имеющие `PeerKind::User`, но `user.is_bot() == true`) попадали в `tg_message_queue` и получали ответы от имени персонажа.
- Попытка периодически пересоздавать `UpdateStream` каждые 15 секунд приводила к лишним повторам `updates.getChannelDifference` по всем каналам аккаунта и была отклонена.

## Решение
- В `crates/persona-tg/src/mtproto.rs` сохранена постоянная push-подписка `updates.next().await` без принудительных реконнектов по таймеру.
- В `handle_update` добавлена проверка `if user.is_bot() { return Ok(()); }`, исключающая попадание сообщений от ботов в `tg_message_queue`.

## Проверка
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace -- --quiet`
