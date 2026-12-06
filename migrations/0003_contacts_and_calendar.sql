-- Карточки контактов (vCard 4.0) и проактивный календарь событий/напоминаний (iCalendar 2.0).

CREATE TABLE IF NOT EXISTS contact_cards (
    person_id TEXT PRIMARY KEY NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    full_name TEXT,
    telegram_username TEXT,
    phone TEXT,
    email TEXT,
    city TEXT,
    timezone TEXT NOT NULL DEFAULT 'Asia/Yekaterinburg',
    interests_json TEXT NOT NULL DEFAULT '[]',
    notes TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS calendar_events (
    id TEXT PRIMARY KEY NOT NULL,
    person_id TEXT REFERENCES persons(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT,
    event_type TEXT NOT NULL CHECK (event_type IN ('followup_ping', 'shared_meeting', 'owner_reminder')),
    trigger_at INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'triggered', 'cancelled', 'skipped')),
    context_hint TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_calendar_events_pending
    ON calendar_events(trigger_at) WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS idx_calendar_events_person
    ON calendar_events(person_id) WHERE person_id IS NOT NULL;
