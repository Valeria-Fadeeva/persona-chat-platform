#!/bin/bash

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

echo "Finish!"
