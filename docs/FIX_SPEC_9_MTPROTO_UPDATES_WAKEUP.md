# Fix Log (SPEC_9): Разрешение `PeerRef` для входящих сообщений MTProto (`sender.to_ref()` + `messages.getDialogs`)

## Симптом
- Входящие личные сообщения от собеседников поступали в `updates.next()` как `Update::NewMessage`, но отбрасывались до записи в `tg_message_queue` (либо застревали в `network_retry` при попытке отправки ответа).
- Сообщения от Telegram-ботов (у которых `PeerKind::User`, но `user.is_bot() == true`) попадали в очередь и получали ответы.

## Причина
1. В `handle_update` стоял ранний выход `let Some(peer_ref) = peer_ref else { return Ok(()); };`. Для входящих сообщений от пользователей, чей диалог ещё не был разрешён в текущей сессии, `message.peer()` возвращал `None`.
2. В `resolve_peer_ref` локальный `client.iter_dialogs()` не видел новых диалогов, пока кэш сессии не обновлялся с сервера Telegram.
3. В `handle_update` отсутствовала фильтрация ботов (`user.is_bot()`).

## Решение
1. В `crates/persona-tg/src/mtproto.rs` (`handle_update`) удалён ранний выход при отсутствии `message.peer()` и добавлено кэширование `PeerRef` из `message.peer()` либо `message.sender()`.
2. В `resolve_peer_ref` добавлен разовый фолбэк-вызов `tl::functions::messages::GetDialogs` (`limit = 20`), подгружающий свежих собеседников в `SqliteSession` при промахе кэша `peer_refs`.
3. В `handle_update` добавлена проверка `if user.is_bot() { return Ok(()); }`.

## Проверка
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace -- --quiet`
- Живой тест в MTProto: входящее сообщение мгновенно попало в `tg_message_queue`, `resolve_peer_ref` нашёл `PeerRef`, выставил статус «в сети» (`account.updateStatus`), отметил прочитанным (`messages.readHistory`), сверил историю (`messages.getHistory`) и штатно отложил отправку до окончания ночного окна сна (`1..8`).
