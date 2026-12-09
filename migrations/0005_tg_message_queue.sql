-- SPEC_9: событийно-управляемая очередь входящих/исходящих сообщений Telegram.
-- Все состояния и причины задержки живут в SQLite и переживают рестарт процесса.

CREATE TABLE IF NOT EXISTS tg_message_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel TEXT NOT NULL CHECK (channel IN ('mtproto', 'bot_api')),
    chat_id INTEGER NOT NULL,
    chat_type TEXT NOT NULL CHECK (chat_type IN ('private', 'group', 'channel')),
    tg_user_id TEXT NOT NULL,
    tg_username TEXT,
    display_name TEXT,
    external_msg_id INTEGER NOT NULL,
    reply_to_external_id INTEGER,
    text TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'sending', 'sent', 'skipped', 'ignored')),
    wait_reason TEXT NOT NULL DEFAULT 'active_dialog'
        CHECK (wait_reason IN ('active_dialog', 'sleep_window', 'owner_intervention', 'boundary_cooldown', 'network_retry')),
    respond_after INTEGER NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0,
    planned_reply_json TEXT,
    sent_external_msg_id INTEGER,
    skip_reason TEXT,
    received_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    sent_at TEXT,
    UNIQUE(channel, chat_id, external_msg_id)
);

CREATE INDEX IF NOT EXISTS idx_tg_queue_due
    ON tg_message_queue(channel, status, respond_after);

CREATE INDEX IF NOT EXISTS idx_tg_queue_chat_status
    ON tg_message_queue(channel, chat_id, status);
