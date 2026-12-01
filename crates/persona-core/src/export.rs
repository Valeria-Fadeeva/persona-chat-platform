// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Экспорт чистых диалогов в формат ChatML JSONL для дообучения QLoRA / DPO.

use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
};

use serde_json::json;
use sqlx::{Row, sqlite::SqlitePool};

use crate::error::CoreResult;

pub async fn export_chatml_jsonl(
    pool: &SqlitePool,
    output_path: &Path,
    system_prompt: &str,
    only_clean: bool,
    min_turns: usize,
) -> CoreResult<u64> {
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let persons_query = if only_clean {
        "SELECT p.id FROM persons p \
         JOIN users u ON u.person_id = p.id \
         WHERE u.is_banned = 0 AND u.trust_score >= 70 \
         GROUP BY p.id"
    } else {
        "SELECT id FROM persons"
    };

    let person_rows = sqlx::query(persons_query).fetch_all(pool).await?;
    let mut writer = BufWriter::new(File::create(output_path)?);
    let mut exported = 0u64;

    for prow in person_rows {
        let person_id: String = prow.try_get("id")?;
        let msg_rows =
            sqlx::query("SELECT role, content FROM messages WHERE person_id = ?1 ORDER BY id ASC")
                .bind(&person_id)
                .fetch_all(pool)
                .await?;

        if msg_rows.len() < min_turns {
            continue;
        }

        let mut messages = Vec::with_capacity(msg_rows.len() + 1);
        messages.push(json!({
            "role": "system",
            "content": system_prompt,
        }));

        for m in msg_rows {
            let role: String = m.try_get("role")?;
            let content: String = m.try_get("content")?;
            if matches!(role.as_str(), "user" | "assistant") && !content.trim().is_empty() {
                messages.push(json!({
                    "role": role,
                    "content": content,
                }));
            }
        }

        if messages.len() > min_turns {
            serde_json::to_writer(&mut writer, &json!({ "messages": messages }))?;
            writer.write_all(b"\n")?;
            exported += 1;
        }
    }

    writer.flush()?;
    Ok(exported)
}
