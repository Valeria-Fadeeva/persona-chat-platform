-- Режимы взаимодействия, ручная пауза и состояние Telegram-чатов.
-- owner_override помечает реплики, написанные владельцем из Userbot.

ALTER TABLE persons
    ADD COLUMN interaction_mode TEXT NOT NULL DEFAULT 'active'
    CHECK (interaction_mode IN ('active', 'manual_pause', 'soft_hold', 'blocked'));

ALTER TABLE persons ADD COLUMN manual_pause_until INTEGER;

ALTER TABLE messages ADD COLUMN owner_override INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS telegram_chats (
    chat_id INTEGER PRIMARY KEY NOT NULL,
    person_id TEXT NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    channel_type TEXT NOT NULL CHECK (channel_type IN ('private', 'group', 'channel')),
    username TEXT,
    last_bot_msg_id INTEGER,
    pending_after_pause INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_telegram_chats_person ON telegram_chats(person_id);
CREATE INDEX IF NOT EXISTS idx_telegram_chats_pending
    ON telegram_chats(pending_after_pause) WHERE pending_after_pause = 1;
