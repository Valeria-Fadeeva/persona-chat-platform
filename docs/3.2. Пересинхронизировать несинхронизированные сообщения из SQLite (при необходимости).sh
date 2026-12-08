#!/bin/bash

DB_PATH="/var/lib/persona-chat-platform/data/persona.db"
TARGET_ID="01a25315-2394-7295-a3a4-39d61474b911"

# 1. Сбросить флаг синхронизации с Hindsight для объединённого профиля
sudo sqlite3 "${DB_PATH}" \
  "UPDATE messages SET hindsight_synced = 0 WHERE person_id = '${TARGET_ID}';"

# 2. Перезапустить сервис, чтобы фоновый воркер заново отправил батчи в Hindsight
sudo systemctl restart persona-web.service

echo "Finish!"
