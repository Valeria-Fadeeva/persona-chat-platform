#!/bin/bash

HINDSIGHT_HOST="127.0.0.1"
HINDSIGHT_PORT="8888"
BANK_ID="social-chat"

# Посмотреть статистику банка памяти (количество узлов, связей и документов)
curl -s "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/v1/default/banks/${BANK_ID}/stats" | jq .

# Или получить последние 10 записей памяти из банка
curl -s "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/v1/default/banks/${BANK_ID}/memories?limit=10" | jq .

echo "Finish!"
