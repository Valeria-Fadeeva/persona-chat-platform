#!/bin/bash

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

echo "Finish!"
