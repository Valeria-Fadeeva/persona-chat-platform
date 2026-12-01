-- Начальная миграция SQLite WAL для persona-chat-platform
-- Включает сквозную идентификацию (persons <-> users <-> identity_links),
-- поддержку Reply (reply_to_message_id), скользящего окна reasoning_trace,
-- типизированной памяти с кривыми Вейбулла и битемпоральностью, а также аудит безопасности.

PRAGMA foreign_keys = ON;

-- 1. Каноническая личность (объединяет профили одного человека на сайте и в Telegram)
CREATE TABLE IF NOT EXISTS persons (
    id TEXT PRIMARY KEY NOT NULL,
    canonical_name TEXT,
    detected_gender TEXT NOT NULL DEFAULT 'unknown' CHECK (detected_gender IN ('unknown', 'male', 'female')),
    gender_confidence REAL NOT NULL DEFAULT 0.0,
    notes TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_persons_updated_at ON persons(updated_at);

-- 2. Канальные аккаунты (Web-гость или Telegram-пользователь)
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY NOT NULL,
    person_id TEXT NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram')),
    external_id TEXT NOT NULL,
    tg_username TEXT,
    display_name TEXT,
    created_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    trust_score INTEGER NOT NULL DEFAULT 100,
    is_banned INTEGER NOT NULL DEFAULT 0,
    ban_reason TEXT,
    UNIQUE(channel, external_id)
);

CREATE INDEX IF NOT EXISTS idx_users_person_id ON users(person_id);
CREATE INDEX IF NOT EXISTS idx_users_tg_username ON users(tg_username) WHERE tg_username IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_users_last_seen ON users(last_seen_at);

-- 3. Журнал сквозного связывания профилей (Web -> Telegram)
CREATE TABLE IF NOT EXISTS identity_links (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id TEXT NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    web_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    tg_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    link_code TEXT UNIQUE,
    method TEXT NOT NULL CHECK (method IN ('invite_code', 'exact_contact', 'pattern_match', 'manual')),
    confidence REAL NOT NULL DEFAULT 1.0,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'confirmed', 'rejected')),
    evidence_json TEXT,
    expires_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_identity_links_person ON identity_links(person_id);
CREATE INDEX IF NOT EXISTS idx_identity_links_code ON identity_links(link_code) WHERE link_code IS NOT NULL;

-- 4. Криптографические веб-сессии
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE,
    fingerprint_hash TEXT,
    ip_subnet TEXT NOT NULL,
    user_agent_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at);

-- 5. Линейная лента сообщений (с поддержкой Reply и reasoning_trace)
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id TEXT NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram')),
    external_msg_id INTEGER,
    reply_to_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system')),
    content TEXT NOT NULL,
    raw_llm_output TEXT,
    reasoning_trace TEXT,
    reasoning_mode TEXT CHECK (reasoning_mode IN ('none', 'low')),
    latency_ms INTEGER,
    tokens_out INTEGER,
    hindsight_synced INTEGER NOT NULL DEFAULT 0,
    qdrant_synced INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_messages_person_created ON messages(person_id, created_at);
CREATE INDEX IF NOT EXISTS idx_messages_user_created ON messages(user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_messages_external_id ON messages(channel, user_id, external_msg_id) WHERE external_msg_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_messages_unsynced_hindsight ON messages(hindsight_synced) WHERE hindsight_synced = 0;
CREATE INDEX IF NOT EXISTS idx_messages_unsynced_qdrant ON messages(qdrant_synced) WHERE qdrant_synced = 0;

-- 6. Типизированная память с кривыми затухания Вейбулла и битемпоральностью (Supersession)
CREATE TABLE IF NOT EXISTS memory_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id TEXT NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    channel TEXT NOT NULL CHECK (channel IN ('web', 'telegram')),
    memory_type TEXT NOT NULL CHECK (memory_type IN ('profile', 'relationship', 'preference', 'fact', 'event', 'context', 'commitment')),
    subject_key TEXT,
    content TEXT NOT NULL,
    veracity TEXT NOT NULL DEFAULT 'stated' CHECK (veracity IN ('stated', 'inferred', 'imported', 'unknown')),
    confidence REAL NOT NULL DEFAULT 1.0,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'open', 'done', 'expired', 'cancelled')),
    valid_from TEXT NOT NULL,
    valid_until TEXT,
    superseded_by INTEGER REFERENCES memory_items(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_active_person ON memory_items(person_id, memory_type) WHERE valid_until IS NULL AND superseded_by IS NULL;
CREATE INDEX IF NOT EXISTS idx_memory_subject_key ON memory_items(person_id, subject_key) WHERE valid_until IS NULL AND superseded_by IS NULL;
CREATE INDEX IF NOT EXISTS idx_memory_temporal ON memory_items(person_id, created_at);

-- 7. Журнал событий безопасности (9-уровневая защита)
CREATE TABLE IF NOT EXISTS security_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ip_hash TEXT NOT NULL,
    user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    level_triggered INTEGER NOT NULL CHECK (level_triggered BETWEEN 1 AND 9),
    event_type TEXT NOT NULL,
    score_delta INTEGER NOT NULL DEFAULT 0,
    details_json TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_security_events_ip ON security_events(ip_hash, created_at);
CREATE INDEX IF NOT EXISTS idx_security_events_user ON security_events(user_id, created_at) WHERE user_id IS NOT NULL;
