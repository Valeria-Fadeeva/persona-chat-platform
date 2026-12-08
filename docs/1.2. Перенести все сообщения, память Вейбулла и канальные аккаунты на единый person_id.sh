#!/bin/bash

DB_PATH="/var/lib/persona-chat-platform/data/persona.db"
TARGET_ID="01a25315-2394-7295-a3a4-39d61474b911"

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
