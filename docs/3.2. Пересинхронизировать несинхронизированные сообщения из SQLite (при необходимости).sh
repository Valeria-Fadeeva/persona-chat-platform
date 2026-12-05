#!/bin/bash

DB_PATH="/var/lib/persona-chat-platform/data/persona.db"
TARGET_ID="01a23665-2dab-77de-9452-469b91178caf"

# 1. Сбросить флаг синхронизации с Hindsight для объединённого профиля
sudo sqlite3 "${DB_PATH}" \
  "UPDATE messages SET hindsight_synced = 0 WHERE person_id = '${TARGET_ID}';"

# 2. Перезапустить сервис, чтобы фоновый воркер заново отправил батчи в Hindsight
sudo systemctl restart persona-web.service

echo "Finish!"
