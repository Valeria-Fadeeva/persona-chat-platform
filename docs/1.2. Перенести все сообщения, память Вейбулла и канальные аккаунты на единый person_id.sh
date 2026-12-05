#!/bin/bash

DB_PATH="/var/lib/persona-chat-platform/data/persona.db"
TARGET_ID="01a23665-2dab-77de-9452-469b91178caf"

sudo sqlite3 "${DB_PATH}" <<EOF
BEGIN TRANSACTION;
UPDATE messages SET person_id = '${TARGET_ID}' WHERE person_id != '${TARGET_ID}';
UPDATE memory_items SET person_id = '${TARGET_ID}' WHERE person_id != '${TARGET_ID}';
UPDATE users SET person_id = '${TARGET_ID}' WHERE person_id != '${TARGET_ID}';
UPDATE identity_links SET person_id = '${TARGET_ID}' WHERE person_id != '${TARGET_ID}';
DELETE FROM persons WHERE id != '${TARGET_ID}';
COMMIT;
VACUUM;
EOF

echo "Finish!"
