-- Расширение карточки контакта (дата рождения), колесо сфер развития и трекер личных задач.

ALTER TABLE contact_cards ADD COLUMN birth_date TEXT;

CREATE TABLE IF NOT EXISTS life_wheel_domains (
    id TEXT PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    current_score INTEGER NOT NULL DEFAULT 5 CHECK (current_score BETWEEN 1 AND 10),
    target_score INTEGER NOT NULL DEFAULT 8 CHECK (target_score BETWEEN 1 AND 10),
    focus_note TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

INSERT OR IGNORE INTO life_wheel_domains (id, slug, title, current_score, target_score, focus_note, sort_order, updated_at)
VALUES
    ('dom-career', 'career_income', 'Карьера, проекты и доход', 5, 9, 'Портфолио, коммерческие навыки и рост дохода', 1, datetime('now')),
    ('dom-health', 'health_wellness', 'Здоровье и профилактика', 5, 8, 'Плановые обследования, режим сна и восстановление', 2, datetime('now')),
    ('dom-fitness', 'fitness_mobility', 'Физическая форма и движение', 5, 8, 'Регулярная активность, баланс и укрепление тела', 3, datetime('now')),
    ('dom-skills', 'skills_learning', 'Навыки и саморазвитие', 6, 9, 'Новые технологии, коммуникация и личные практики', 4, datetime('now')),
    ('dom-finance', 'finance_docs', 'Финансы, документы и учёт', 5, 8, 'Бюджет, накопления, документы и налоговые вычеты', 5, datetime('now')),
    ('dom-digital', 'digital_order', 'Цифровой порядок и среда', 6, 9, 'Структура архивов, автоматизация и рабочее пространство', 6, datetime('now'));

CREATE TABLE IF NOT EXISTS life_tasks (
    id TEXT PRIMARY KEY NOT NULL,
    domain_id TEXT REFERENCES life_wheel_domains(id) ON DELETE SET NULL,
    title TEXT NOT NULL,
    details TEXT,
    due_at INTEGER,
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'in_progress', 'done', 'archived')),
    priority INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 1 AND 3),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_life_tasks_status ON life_tasks(status, priority);
