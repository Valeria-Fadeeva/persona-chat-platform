#!/bin/bash

DB_PATH="/var/lib/persona-chat-platform/data/persona.db"

sudo sqlite3 "${DB_PATH}" \
  "SELECT p.id, p.canonical_name, p.detected_gender, COUNT(m.id) AS msg_count
   FROM persons p
   LEFT JOIN messages m ON m.person_id = p.id
   GROUP BY p.id
   ORDER BY msg_count DESC;"

echo "Finish!"
