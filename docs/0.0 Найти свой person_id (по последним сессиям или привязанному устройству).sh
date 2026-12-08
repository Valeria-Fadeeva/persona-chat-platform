#!/bin/bash

# Найти свой person_id (по последним сессиям или привязанному устройству)
sudo sqlite3 /var/lib/persona-chat-platform/data/persona.db \
  "SELECT p.id, p.canonical_name, p.created_at, u.channel, u.external_id
   FROM persons p
   LEFT JOIN users u ON u.person_id = p.id
   ORDER BY p.created_at DESC LIMIT 10;"
