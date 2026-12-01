#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Идемпотентная инициализация коллекций Qdrant (Melawy Linux + persona-chat-platform)
# и банка памяти social-chat в Hindsight.

set -euo pipefail

QDRANT_HOST="${QDRANT_HOST:-127.0.0.1}"
QDRANT_PORT="${QDRANT_PORT:-6333}"
HINDSIGHT_HOST="${HINDSIGHT_HOST:-127.0.0.1}"
HINDSIGHT_PORT="${HINDSIGHT_PORT:-8888}"
VECTOR_SIZE="${VECTOR_SIZE:-1024}"

SYS_COLLECTIONS=("melawy_headers" "melawy_pkgconfig" "melawy_man")
PERSONA_COLLECTION="social_chat_episodes"
HINDSIGHT_BANK="social-chat"

check_qdrant() {
    echo "[*] Проверка Qdrant (${QDRANT_HOST}:${QDRANT_PORT})..."
    if ! curl -fsS "http://${QDRANT_HOST}:${QDRANT_PORT}/readyz" >/dev/null 2>&1; then
        echo "[!] Ошибка: Qdrant недоступен на ${QDRANT_HOST}:${QDRANT_PORT}" >&2
        exit 1
    fi
}

create_collection_if_missing() {
    local col="$1"
    local code
    code=$(curl -s -o /dev/null -w "%{http_code}" "http://${QDRANT_HOST}:${QDRANT_PORT}/collections/${col}")
    if [[ "${code}" == "200" ]]; then
        echo "[=] Коллекция '${col}' уже существует."
        return 0
    fi

    echo "[+] Создаём коллекцию '${col}' (Cosine, dim=${VECTOR_SIZE}, int8 in RAM, on_disk=true)..."
    curl -fsS -X PUT "http://${QDRANT_HOST}:${QDRANT_PORT}/collections/${col}" \
        -H "Content-Type: application/json" \
        -d @- <<EOF >/dev/null
{
  "vectors": { "size": ${VECTOR_SIZE}, "distance": "Cosine", "on_disk": true },
  "quantization_config": { "scalar": { "type": "int8", "quantile": 0.99, "always_ram": true } },
  "hnsw_config": { "m": 16, "ef_construct": 128, "full_scan_threshold": 10000, "on_disk": false },
  "optimizers_config": { "deleted_threshold": 0.2, "vacuum_min_vector_number": 1000, "default_segment_number": 4, "memmap_threshold": 20000 },
  "on_disk_payload": true
}
EOF
}

create_payload_index() {
    local col="$1" field="$2" schema="$3"
    curl -fsS -X PUT "http://${QDRANT_HOST}:${QDRANT_PORT}/collections/${col}/index?wait=true" \
        -H "Content-Type: application/json" \
        -d "{\"field_name\": \"${field}\", \"field_schema\": \"${schema}\"}" >/dev/null
}

init_hindsight_bank() {
    echo "[*] Проверка Hindsight (${HINDSIGHT_HOST}:${HINDSIGHT_PORT}, банк '${HINDSIGHT_BANK}')..."
    if ! curl -fsS "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/health" >/dev/null 2>&1; then
        echo "[!] Предупреждение: Hindsight недоступен на ${HINDSIGHT_HOST}:${HINDSIGHT_PORT}, пропускаем." >&2
        return 0
    fi
    local code
    code=$(curl -s -o /dev/null -w "%{http_code}" "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/v1/default/banks/${HINDSIGHT_BANK}")
    if [[ "${code}" == "200" ]]; then
        echo "[=] Банк Hindsight '${HINDSIGHT_BANK}' уже существует."
        return 0
    fi
    echo "[+] Создаём банк Hindsight '${HINDSIGHT_BANK}'..."
    curl -fsS -X PUT "http://${HINDSIGHT_HOST}:${HINDSIGHT_PORT}/v1/default/banks/${HINDSIGHT_BANK}" \
        -H "Content-Type: application/json" \
        -d '{"name": "Social Chat Persona Memory", "mission": "Хранение фактов, предпочтений, событий и обязательств собеседников в живом общении."}' >/dev/null
}

main() {
    check_qdrant

    for col in "${SYS_COLLECTIONS[@]}"; do
        create_collection_if_missing "${col}"
        create_payload_index "${col}" "file_path" "keyword"
        create_payload_index "${col}" "package_name" "keyword"
        create_payload_index "${col}" "doc_type" "keyword"
        create_payload_index "${col}" "symbol_or_section" "keyword"
    done

    create_collection_if_missing "${PERSONA_COLLECTION}"
    create_payload_index "${PERSONA_COLLECTION}" "person_id" "keyword"
    create_payload_index "${PERSONA_COLLECTION}" "user_id" "keyword"
    create_payload_index "${PERSONA_COLLECTION}" "channel" "keyword"
    create_payload_index "${PERSONA_COLLECTION}" "created_at_ts" "integer"

    init_hindsight_bank
    echo "[✓] Qdrant (Melawy Linux + Persona) и Hindsight успешно инициализированы."
}

main "$@"
