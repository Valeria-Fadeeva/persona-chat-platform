// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://www.gnu.org/licenses/agpl-3.0.html>.

//! Интеграция с долговременной памятью:
//! 1. `BgeClient` (`127.0.0.1:8081`) — векторизация 1024d.
//! 2. `QdrantClient` (`127.0.0.1:6333`) — автосоздание `social_chat_episodes` (`int8` + `on_disk`),
//!    регистрация payload-индексов, поиск по `person_id` с `rescore` и перепривязка при слиянии.
//! 3. `HindsightClient` (`127.0.0.1:8888`, банк `social-chat`) — `recall` и неблокирующий `retain`.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    config::{BgeConfig, HindsightConfig, MemoryConfig, QdrantConfig},
    error::{CoreError, CoreResult},
};

#[derive(Clone)]
pub struct BgeClient {
    http: reqwest::Client,
    cfg: BgeConfig,
}

impl BgeClient {
    pub fn new(cfg: BgeConfig) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { http, cfg })
    }

    pub async fn embed_one(&self, text: &str) -> CoreResult<Vec<f32>> {
        let body = json!({
            "model": self.cfg.model_name,
            "input": text,
        });
        let mut req = self.http.post(self.cfg.embeddings_url()).json(&body);
        if let Some(api_key) = self.cfg.resolve_api_key() {
            req = req.bearer_auth(api_key);
        }
        let resp: Value = req.send().await?.error_for_status()?.json().await?;

        let vec_vals = resp
            .get("data")
            .and_then(|d| d.get(0))
            .and_then(|item| item.get("embedding"))
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::Config("BGE вернул некорректный ответ embeddings".into()))?;

        let out: Vec<f32> = vec_vals
            .iter()
            .filter_map(|v| v.as_f64().map(|f| f as f32))
            .collect();
        if out.len() != self.cfg.vector_dim {
            return Err(CoreError::DimensionMismatch {
                expected: self.cfg.vector_dim,
                actual: out.len(),
            });
        }
        Ok(out)
    }
}

#[derive(Clone)]
pub struct QdrantClient {
    http: reqwest::Client,
    cfg: QdrantConfig,
    vector_dim: usize,
}

impl QdrantClient {
    pub fn new(cfg: QdrantConfig, vector_dim: usize) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            http,
            cfg,
            vector_dim,
        })
    }

    /// Идемпотентная инициализация коллекции `social_chat_episodes` и payload-индексов.
    pub async fn ensure_collection(&self) -> CoreResult<()> {
        let check = self.http.get(self.cfg.collection_url()).send().await?;
        if check.status() == reqwest::StatusCode::NOT_FOUND {
            let create_body = json!({
                "vectors": {
                    "size": self.vector_dim,
                    "distance": "Cosine",
                    "on_disk": true
                },
                "quantization_config": {
                    "scalar": {
                        "type": "int8",
                        "quantile": self.cfg.quantization_quantile,
                        "always_ram": true
                    }
                },
                "hnsw_config": {
                    "m": self.cfg.hnsw_m,
                    "ef_construct": self.cfg.hnsw_ef_construct,
                    "full_scan_threshold": 10000,
                    "on_disk": false
                },
                "optimizers_config": {
                    "deleted_threshold": 0.2,
                    "vacuum_min_vector_number": 1000,
                    "default_segment_number": 4,
                    "memmap_threshold": 20000
                },
                "on_disk_payload": true
            });
            self.http
                .put(self.cfg.collection_url())
                .json(&create_body)
                .send()
                .await?
                .error_for_status()?;
        }

        for (field, schema) in [
            ("person_id", "keyword"),
            ("user_id", "keyword"),
            ("channel", "keyword"),
            ("created_at_ts", "integer"),
        ] {
            let idx_body = json!({ "field_name": field, "field_schema": schema });
            self.http
                .put(self.cfg.index_url())
                .json(&idx_body)
                .send()
                .await?
                .error_for_status()?;
        }
        Ok(())
    }

    pub async fn upsert_episode(
        &self,
        person_id: &str,
        user_id: &str,
        channel: &str,
        created_at_ts: i64,
        text: &str,
        vector: Vec<f32>,
    ) -> CoreResult<()> {
        let point_id = Uuid::new_v4().to_string();
        let body = json!({
            "points": [{
                "id": point_id,
                "vector": vector,
                "payload": {
                    "person_id": person_id,
                    "user_id": user_id,
                    "channel": channel,
                    "created_at_ts": created_at_ts,
                    "text": text,
                }
            }]
        });
        self.http
            .put(self.cfg.points_url())
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn search_episodes(
        &self,
        person_id: &str,
        query_vector: Vec<f32>,
        limit: usize,
    ) -> CoreResult<Vec<(String, f32)>> {
        let body = json!({
            "vector": query_vector,
            "limit": limit,
            "with_payload": true,
            "filter": {
                "must": [
                    { "key": "person_id", "match": { "value": person_id } }
                ]
            },
            "params": {
                "hnsw_ef": self.cfg.hnsw_ef_search,
                "exact": false,
                "quantization": {
                    "ignore": false,
                    "rescore": true,
                    "oversampling": self.cfg.oversampling
                }
            }
        });
        let resp: Value = self
            .http
            .post(self.cfg.search_url())
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut out = Vec::new();
        if let Some(arr) = resp.get("result").and_then(Value::as_array) {
            for item in arr {
                let score = item.get("score").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                if let Some(txt) = item
                    .get("payload")
                    .and_then(|p| p.get("text"))
                    .and_then(Value::as_str)
                {
                    out.push((txt.to_string(), score));
                }
            }
        }
        Ok(out)
    }
}

#[derive(Clone)]
pub struct HindsightClient {
    http: reqwest::Client,
    cfg: HindsightConfig,
}

impl HindsightClient {
    pub fn new(cfg: HindsightConfig) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { http, cfg })
    }

    pub async fn ensure_bank(&self) -> CoreResult<()> {
        let check = self.http.get(self.cfg.bank_url()).send().await?;
        if check.status() == reqwest::StatusCode::NOT_FOUND {
            let body = json!({
                "name": "Social Chat Persona Memory",
                "mission": "Хранение фактов, предпочтений, событий и обязательств собеседников."
            });
            self.http
                .put(self.cfg.bank_url())
                .json(&body)
                .send()
                .await?
                .error_for_status()?;
        }
        Ok(())
    }

    pub async fn recall_facts(&self, person_id: &str, query: &str) -> CoreResult<Vec<String>> {
        let body = json!({
            "query": format!("[person:{person_id}] {query}"),
            "budget": "low",
        });
        let resp: Value = self
            .http
            .post(self.cfg.recall_url())
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut facts = Vec::new();
        if let Some(arr) = resp.get("results").and_then(Value::as_array) {
            for item in arr.iter().take(6) {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    facts.push(t.to_string());
                }
            }
        }
        Ok(facts)
    }

    pub async fn retain_turn(
        &self,
        person_id: &str,
        channel: &str,
        user_text: &str,
        assistant_text: &str,
    ) -> CoreResult<()> {
        let content = format!(
            "Собеседник ({channel}, person_id={person_id}): {user_text}\nОтвет: {assistant_text}"
        );
        let body = json!({
            "items": [{
                "content": content,
                "context": format!("person:{person_id}"),
            }],
            "async": true
        });
        self.http
            .post(self.cfg.retain_url())
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct RetainTask {
    pub person_id: String,
    pub user_id: String,
    pub channel: String,
    pub created_at_ts: i64,
    pub user_text: String,
    pub assistant_text: String,
}

#[derive(Clone)]
pub struct MemoryHub {
    pub bge: BgeClient,
    pub qdrant: QdrantClient,
    pub hindsight: HindsightClient,
    retain_tx: tokio::sync::mpsc::UnboundedSender<RetainTask>,
}

impl MemoryHub {
    pub fn spawn(cfg: &MemoryConfig) -> CoreResult<Self> {
        let bge = BgeClient::new(cfg.bge.clone())?;
        let qdrant = QdrantClient::new(cfg.qdrant.clone(), cfg.bge.vector_dim)?;
        let hindsight = HindsightClient::new(cfg.hindsight.clone())?;

        let (retain_tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<RetainTask>();
        let bge_w = bge.clone();
        let qdrant_w = qdrant.clone();
        let hindsight_w = hindsight.clone();

        tokio::spawn(async move {
            while let Some(task) = rx.recv().await {
                let episode = format!(
                    "Пользователь: {}\nОтвет: {}",
                    task.user_text, task.assistant_text
                );
                if let Ok(vec) = bge_w.embed_one(&episode).await
                    && let Err(e) = qdrant_w
                        .upsert_episode(
                            &task.person_id,
                            &task.user_id,
                            &task.channel,
                            task.created_at_ts,
                            &episode,
                            vec,
                        )
                        .await
                {
                    tracing::warn!("AsyncRetain Qdrant error: {e}");
                }

                if let Err(e) = hindsight_w
                    .retain_turn(
                        &task.person_id,
                        &task.channel,
                        &task.user_text,
                        &task.assistant_text,
                    )
                    .await
                {
                    tracing::warn!("AsyncRetain Hindsight error: {e}");
                }
            }
        });

        Ok(Self {
            bge,
            qdrant,
            hindsight,
            retain_tx,
        })
    }

    pub async fn init_storage(&self) {
        if let Err(e) = self.qdrant.ensure_collection().await {
            tracing::warn!("Qdrant ensure_collection: {e}");
        }
        if let Err(e) = self.hindsight.ensure_bank().await {
            tracing::warn!("Hindsight ensure_bank: {e}");
        }
    }

    pub fn enqueue_retain(&self, task: RetainTask) {
        let _ = self.retain_tx.send(task);
    }

    /// Параллельный сбор контекста из Qdrant, Hindsight и SQLite WAL (`Polyphonic Recall`).
    pub async fn polyphonic_recall(
        &self,
        pool: &sqlx::sqlite::SqlitePool,
        person_id: &str,
        query_text: &str,
    ) -> (String, bool, bool) {
        let typed_fut = crate::db::recall_typed_memories(pool, person_id, 6);
        let hindsight_fut = self.hindsight.recall_facts(person_id, query_text);
        let vec_fut = async {
            let emb = self.bge.embed_one(query_text).await?;
            self.qdrant.search_episodes(person_id, emb, 4).await
        };

        let (typed_res, hs_res, vec_res) = tokio::join!(typed_fut, hindsight_fut, vec_fut);

        let mut lines = Vec::new();
        let mut has_open_commitment = false;

        if let Ok(items) = typed_res {
            for it in items {
                if it.memory_type == crate::weibull::MemoryType::Commitment && it.status == "open" {
                    has_open_commitment = true;
                    lines.push(format!("- [Открытая договорённость]: {}", it.content));
                } else {
                    lines.push(format!("- {}", it.content));
                }
            }
        }
        if let Ok(facts) = hs_res {
            for f in facts {
                if !lines.iter().any(|l| l.contains(&f)) {
                    lines.push(format!("- {f}"));
                }
            }
        }
        if let Ok(episodes) = vec_res {
            for (ep, score) in episodes {
                if score >= 0.62 {
                    let short: String = ep.chars().take(180).collect();
                    lines.push(format!("- [Из прошлых разговоров]: {short}"));
                }
            }
        }

        if lines.is_empty() {
            (
                "Пока нет сохранённых сведений о собеседнике".to_string(),
                false,
                false,
            )
        } else {
            let rich = lines.len() >= 2;
            (lines.join("\n"), has_open_commitment, rich)
        }
    }
}
