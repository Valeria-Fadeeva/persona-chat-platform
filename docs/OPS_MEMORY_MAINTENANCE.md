# Обслуживание баз данных памяти Алисы (SQLite, Qdrant, Hindsight)

> **Целевой единый профиль (основной `person_id`):** `01a23665-2dab-77de-9452-469b91178caf`

---

## 1. SQLite (`/var/lib/persona-chat-platform/data/persona.db`)

### 1.1. Посмотреть все профили и количество сообщений перед объединением
```bash
DB_PATH="/var/lib/persona-chat-platform/data/persona.db"

sudo sqlite3 "${DB_PATH}" \
  "SELECT p.id, p.canonical_name, p.detected_gender, COUNT(m.id) AS msg_count
   FROM persons p
   LEFT JOIN messages m ON m.person_id = p.id
   GROUP BY p.id
   ORDER BY msg_count DESC;"
```

### 1.2. Перенести все сообщения, память Вейбулла и канальные аккаунты на единый `person_id`
```bash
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
```

---

## 2. Qdrant (коллекция `social_chat_episodes`)

### 2.1. Переписать `person_id` во всех точках коллекции на единый ID
В Qdrant есть нативный эндпоинт массового обновления `payload` по фильтру, поэтому пересчитывать эмбеддинги через BGE не нужно — все существующие векторы мгновенно привяжутся к твоему `person_id`:

```bash
QDRANT_HOST="127.0.0.1"
QDRANT_PORT="6333"
QDRANT_ENDPOINT="/collections/social_chat_episodes/points/payload"
TARGET_ID="01a23665-2dab-77de-9452-469b91178caf"

curl -s -X POST "http://${QDRANT_HOST}:${QDRANT_PORT}${QDRANT_ENDPOINT}" \
  -H "Content-Type: application/json" \
  -d "{
    \"payload\": {
      \"person_id\": \"${TARGET_ID}\"
    },
    \"filter\": {
      \"must_not\": [
        {
          \"key\": \"person_id\",
          \"match\": {
            \"value\": \"${TARGET_ID}\"
          }
        }
      ]
    }
  }"
```

### 2.2. Проверить количество точек в Qdrant под твоим `person_id`
```bash
QDRANT_HOST="127.0.0.1"
QDRANT_PORT="6333"
QDRANT_COUNT_ENDPOINT="/collections/social_chat_episodes/points/count"
TARGET_ID="01a23665-2dab-77de-9452-469b91178caf"

curl -s -X POST "http://${QDRANT_HOST}:${QDRANT_PORT}${QDRANT_COUNT_ENDPOINT}" \
  -H "Content-Type: application/json" \
  -d "{
    \"filter\": {
      \"must\": [
        {
          \"key\": \"person_id\",
          \"match\": {
            \"value\": \"${TARGET_ID}\"
          }
        }
      ]
    },
    \"exact\": true
  }"
```

---

## 3. Hindsight (банк `social-chat`)

### 3.1. Проверить статистику банка `social-chat`
```bash
HINDSIGHT_HOST="127.0.0.1"
HINDSIGHT_PORT="8888"
BANK_ID="social-chat"

# Посмотреть статистику банка памяти (количество узлов, связей и документов)
curl -s "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/v1/default/banks/${BANK_ID}/stats" | jq .

# Или получить последние 10 записей памяти из банка
curl -s "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/v1/default/banks/${BANK_ID}/memories?limit=10" | jq .
```

### 3.2. Пересинхронизировать несинхронизированные сообщения из SQLite (при необходимости)
После объединения `messages` в SQLite (шаг 1.2) можно сбросить флаг `hindsight_synced = 0` (после очистки старого банка, если в Hindsight были дубли под старыми тегами `person_id`), и фоновый воркер `persona-web` при запуске сам зальёт всю объединённую историю батчами по `backfill_batch_size` под твоим единым `01a23665-2dab-77de-9452-469b91178caf`.

```bash
DB_PATH="/var/lib/persona-chat-platform/data/persona.db"
TARGET_ID="01a23665-2dab-77de-9452-469b91178caf"

# 1. Сбросить флаг синхронизации с Hindsight для объединённого профиля
sudo sqlite3 "${DB_PATH}" \
  "UPDATE messages SET hindsight_synced = 0 WHERE person_id = '${TARGET_ID}';"

# 2. Перезапустить сервис, чтобы фоновый воркер заново отправил батчи в Hindsight
sudo systemctl restart persona-web.service
```