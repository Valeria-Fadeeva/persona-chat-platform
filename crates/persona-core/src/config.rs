// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Загрузка и валидация `config.toml` для `persona-chat-platform`.
//! Инвариант: все сетевые адреса задаются раздельно через `host`, `port` и `endpoint`.

use std::{fs, path::Path};

use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub persona: PersonaConfig,
    pub llm: LlmConfig,
    pub memory: MemoryConfig,
    pub identity_linker: IdentityLinkerConfig,
    #[serde(default)]
    pub owner: OwnerConfig,
    pub security: SecurityConfig,
    pub telegram: TelegramConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub bind_host: String,
    pub bind_port: u16,
    pub public_origin: String,
    pub database_path: String,
    pub prompts_dir: String,
    pub system_prompt_file: String,
    pub max_body_bytes: usize,
    pub max_message_chars: usize,
    pub history_limit: i64,
    pub debounce_window_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonaConfig {
    pub name: String,
    pub age: u8,
    pub bio: String,
    pub timezone: String,
    pub location_label: String,
    pub time_cache_bucket_minutes: u32,
    pub tg_username: String,
}

impl PersonaConfig {
    pub fn parsed_timezone(&self) -> CoreResult<Tz> {
        self.timezone
            .parse::<Tz>()
            .map_err(|e| CoreError::Config(format!("неверная таймзона '{}': {e}", self.timezone)))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    pub host: String,
    pub port: u16,
    pub chat_endpoint: String,
    pub models_endpoint: String,
    pub model_name: String,
    #[serde(default = "default_slot_ctx_tokens")]
    pub slot_ctx_tokens: usize,
    #[serde(default = "default_compaction_threshold_ratio")]
    pub compaction_threshold_ratio: f32,
    #[serde(default = "default_trust_tier_header")]
    pub trust_tier_header: String,
    #[serde(default = "default_trust_tier_value")]
    pub trust_tier_value: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    pub request_timeout_secs: u64,
    pub max_concurrent_slots: usize,
    pub thinking_word_threshold: usize,
    pub thinking_budget_tokens: u32,
    pub preserve_thinking_window: usize,
    pub fast_max_tokens: u32,
    pub thoughtful_max_tokens: u32,
    pub temperature: f32,
    pub top_p: f32,
    pub top_k: i32,
    pub min_p: f32,
    pub dry_multiplier: f32,
    pub bubble_merge_max_chars: usize,
    pub bubble_merge_max_words: usize,
    pub max_bubbles_per_turn: usize,
    pub typing_ms_per_char: u64,
    pub typing_jitter_min_ms: u64,
    pub typing_jitter_max_ms: u64,
    pub typing_clamp_min_ms: u64,
    pub typing_clamp_max_ms: u64,
}

fn default_trust_tier_header() -> String {
    "X-Trust-Tier".into()
}

fn default_trust_tier_value() -> String {
    "untrusted_persona".into()
}

fn default_slot_ctx_tokens() -> usize {
    8192
}

fn default_compaction_threshold_ratio() -> f32 {
    0.75
}

impl LlmConfig {
    pub fn chat_url(&self) -> String {
        format!("http://{}:{}{}", self.host, self.port, self.chat_endpoint)
    }

    pub fn models_url(&self) -> String {
        format!("http://{}:{}{}", self.host, self.port, self.models_endpoint)
    }

    pub fn resolve_api_key(&self) -> Option<String> {
        let env_name = self.api_key_env.as_deref()?.trim();
        if env_name.is_empty() {
            return None;
        }
        std::env::var(env_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryConfig {
    pub hindsight: HindsightConfig,
    pub bge: BgeConfig,
    pub qdrant: QdrantConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HindsightConfig {
    pub host: String,
    pub port: u16,
    pub banks_endpoint: String,
    pub retain_endpoint: String,
    pub recall_endpoint: String,
    pub bank_id: String,
    pub language: String,
    pub backfill_batch_size: usize,
}

impl HindsightConfig {
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    pub fn bank_url(&self) -> String {
        format!(
            "{}{}/{}",
            self.base_url(),
            self.banks_endpoint,
            self.bank_id
        )
    }

    pub fn retain_url(&self) -> String {
        format!("{}{}", self.base_url(), self.retain_endpoint)
    }

    pub fn recall_url(&self) -> String {
        format!("{}{}", self.base_url(), self.recall_endpoint)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BgeConfig {
    pub host: String,
    pub port: u16,
    pub embeddings_endpoint: String,
    pub model_name: String,
    pub vector_dim: usize,
    #[serde(default)]
    pub api_key_env: Option<String>,
}

impl BgeConfig {
    pub fn embeddings_url(&self) -> String {
        format!(
            "http://{}:{}{}",
            self.host, self.port, self.embeddings_endpoint
        )
    }

    pub fn resolve_api_key(&self) -> Option<String> {
        let env_name = self.api_key_env.as_deref()?.trim();
        if env_name.is_empty() {
            return None;
        }
        std::env::var(env_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QdrantConfig {
    pub host: String,
    pub http_port: u16,
    pub grpc_port: u16,
    pub collections_endpoint: String,
    pub collection_name: String,
    pub hnsw_m: u32,
    pub hnsw_ef_construct: u32,
    pub hnsw_ef_search: u32,
    pub quantization_quantile: f32,
    pub oversampling: f32,
}

impl QdrantConfig {
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.http_port)
    }

    pub fn collection_url(&self) -> String {
        format!(
            "{}{}/{}",
            self.base_url(),
            self.collections_endpoint,
            self.collection_name
        )
    }

    pub fn index_url(&self) -> String {
        format!("{}/index?wait=true", self.collection_url())
    }

    pub fn points_url(&self) -> String {
        format!("{}/points?wait=true", self.collection_url())
    }

    pub fn search_url(&self) -> String {
        format!("{}/points/search", self.collection_url())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityLinkerConfig {
    pub invite_code_ttl_hours: i64,
    pub pattern_match_lookback_days: i64,
    pub auto_link_threshold: f32,
    pub soft_recognize_threshold: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    pub session_ttl_hours: i64,
    pub pow_default_difficulty_bits: u8,
    pub pow_elevated_difficulty_bits: u8,
    pub pow_elevated_trust_threshold: i32,
    pub tarpit_trust_threshold: i32,
    pub ban_trust_threshold: i32,
    pub rate_limit_per_ip_per_min: u32,
    pub rate_limit_per_session_per_min: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerConfig {
    /// Канонический `person_id` владельца из `persons`; пустое значение отключает проверку.
    pub canonical_person_id: String,
    /// Telegram `user_id` владельца; `0` означает, что проверка не применяется.
    #[serde(default)]
    pub telegram_user_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramProxyMode {
    #[default]
    AutoCascade,
    Direct,
    Socks5,
    WsProxy,
    Tor,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct TelegramProxyConfig {
    pub mode: TelegramProxyMode,
    pub host: String,
    pub port: u16,
    pub endpoint: String,
    pub username: Option<String>,
    pub password_env: Option<String>,
    pub connect_timeout_ms: u64,
    pub request_timeout_secs: u64,
    pub max_fast_reconnect_attempts: u32,
    pub offline_retry_interval_secs: u64,
    pub scan_socks5_ports: Vec<u16>,
    pub tor_ports: Vec<u16>,
    pub allow_tor_fallback: bool,
    pub vpn_systemd_unit: Option<String>,
    pub apply_to_bot_api: bool,
}

impl Default for TelegramProxyConfig {
    fn default() -> Self {
        Self {
            mode: TelegramProxyMode::AutoCascade,
            host: "127.0.0.1".to_string(),
            port: 1080,
            endpoint: "/apiws".to_string(),
            username: None,
            password_env: None,
            connect_timeout_ms: 2500,
            request_timeout_secs: 20,
            max_fast_reconnect_attempts: 5,
            offline_retry_interval_secs: 1800,
            scan_socks5_ports: vec![1080, 10808, 2080, 7890],
            tor_ports: vec![9050, 9150],
            allow_tor_fallback: true,
            vpn_systemd_unit: None,
            apply_to_bot_api: true,
        }
    }
}

fn percent_encode_userinfo(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

impl TelegramProxyConfig {
    /// Прочитать пароль SOCKS5 из переменной окружения, не логируя его значение.
    pub fn resolve_password(&self) -> Option<String> {
        let env_name = self.password_env.as_deref()?.trim();
        if env_name.is_empty() {
            return None;
        }
        std::env::var(env_name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    /// Собрать `socks5://host:port` из раздельных полей конфигурации.
    pub fn socks5_uri(&self) -> CoreResult<String> {
        let mut uri = String::from("socks5://");
        if let Some(username) = self
            .username
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            uri.push_str(&percent_encode_userinfo(username.trim()));
            if let Some(password) = self.resolve_password() {
                uri.push(':');
                uri.push_str(&percent_encode_userinfo(&password));
            }
            uri.push('@');
        }
        uri.push_str(&self.host);
        uri.push(':');
        uri.push_str(&self.port.to_string());
        Ok(uri)
    }

    pub fn validate(&self) -> CoreResult<()> {
        let host = self.host.trim();
        if host.is_empty()
            || host
                .chars()
                .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '@' | ':' | '?' | '#'))
        {
            return Err(CoreError::Config(
                "telegram.proxy.host должен быть hostname или IPv4 без схемы и порта".into(),
            ));
        }
        if self.port == 0 {
            return Err(CoreError::Config(
                "telegram.proxy.port должен быть > 0".into(),
            ));
        }
        if !self.endpoint.starts_with('/') || self.endpoint.contains('?') {
            return Err(CoreError::Config(
                "telegram.proxy.endpoint должен начинаться с '/' и не содержать '?'".into(),
            ));
        }
        if self.connect_timeout_ms == 0 {
            return Err(CoreError::Config(
                "telegram.proxy.connect_timeout_ms должен быть > 0".into(),
            ));
        }
        if self.request_timeout_secs == 0 {
            return Err(CoreError::Config(
                "telegram.proxy.request_timeout_secs должен быть > 0".into(),
            ));
        }
        if self.max_fast_reconnect_attempts == 0 {
            return Err(CoreError::Config(
                "telegram.proxy.max_fast_reconnect_attempts должен быть > 0".into(),
            ));
        }
        if self.offline_retry_interval_secs < 60 {
            return Err(CoreError::Config(
                "telegram.proxy.offline_retry_interval_secs должен быть >= 60".into(),
            ));
        }
        if self.scan_socks5_ports.contains(&0) || self.tor_ports.contains(&0) {
            return Err(CoreError::Config(
                "telegram.proxy: порты в scan_socks5_ports и tor_ports должны быть > 0".into(),
            ));
        }
        if self
            .vpn_systemd_unit
            .as_deref()
            .is_some_and(|unit| unit.trim().is_empty())
        {
            return Err(CoreError::Config(
                "telegram.proxy.vpn_systemd_unit не может быть пустым".into(),
            ));
        }
        let has_password_env = self
            .password_env
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());
        let has_username = self
            .username
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());
        if has_password_env && !has_username {
            return Err(CoreError::Config(
                "telegram.proxy.password_env требует непустой username".into(),
            ));
        }
        Ok(())
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramConfig {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub userbot_enabled: bool,
    #[serde(default)]
    pub bot_api_enabled: bool,
    pub session_db_path: String,
    pub debounce_min_secs: u64,
    pub debounce_max_secs: u64,
    pub sleep_start_hour: u32,
    pub sleep_end_hour: u32,
    #[serde(default)]
    pub bot_token_env: Option<String>,
    #[serde(default)]
    pub api_id_env: Option<String>,
    #[serde(default)]
    pub api_hash_env: Option<String>,
    #[serde(default)]
    pub phone_env: Option<String>,
    #[serde(default)]
    pub password_2fa_env: Option<String>,
    #[serde(default = "default_manual_pause_secs")]
    pub manual_pause_secs: u64,
    #[serde(default = "default_boundary_cooldown_secs")]
    pub boundary_cooldown_secs: u64,
    #[serde(default)]
    pub proxy: TelegramProxyConfig,
}

fn default_manual_pause_secs() -> u64 {
    300
}

fn default_boundary_cooldown_secs() -> u64 {
    1800
}

impl TelegramConfig {
    /// Прочитать секрет по имени env-переменной, не помещая значение в конфиг и логи.
    pub fn resolve_secret(env_name: Option<&str>, label: &str) -> CoreResult<String> {
        let name = env_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| CoreError::Config(format!("{label}: не задано имя env-переменной")))?;
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                CoreError::Config(format!(
                    "{label}: env-переменная '{name}' пуста или не задана"
                ))
            })
    }
}

impl AppConfig {
    pub fn load(path: &Path) -> CoreResult<Self> {
        let raw = fs::read_to_string(path).map_err(|e| {
            CoreError::Config(format!("не удалось прочитать '{}': {e}", path.display()))
        })?;
        let cfg: Self = toml::from_str(&raw)
            .map_err(|e| CoreError::Config(format!("ошибка синтаксиса TOML: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.server.bind_port == 0 || self.llm.port == 0 {
            return Err(CoreError::Config("порт не может быть равен 0".into()));
        }
        if !self.llm.chat_endpoint.starts_with('/') || !self.llm.models_endpoint.starts_with('/') {
            return Err(CoreError::Config(
                "endpoint LLM должен начинаться с '/'".into(),
            ));
        }
        if self.llm.model_name.trim().eq_ignore_ascii_case("auto") {
            return Err(CoreError::Config(
                "инвариант безопасности: запрещено использовать model_name = 'auto'".into(),
            ));
        }
        if self.llm.slot_ctx_tokens == 0 {
            return Err(CoreError::Config("slot_ctx_tokens должен быть > 0".into()));
        }
        let ratio = self.llm.compaction_threshold_ratio;
        if !ratio.is_finite() || ratio <= 0.0 || ratio > 1.0 {
            return Err(CoreError::Config(
                "compaction_threshold_ratio должен быть в диапазоне (0..=1]".into(),
            ));
        }
        self.persona.parsed_timezone()?;
        if self.persona.time_cache_bucket_minutes == 0 {
            return Err(CoreError::Config(
                "time_cache_bucket_minutes должен быть > 0".into(),
            ));
        }
        if self.memory.bge.vector_dim == 0 {
            return Err(CoreError::Config("vector_dim должен быть > 0".into()));
        }
        if self.identity_linker.auto_link_threshold < 0.90 {
            return Err(CoreError::Config(
                "auto_link_threshold должен быть >= 0.90 для защиты от захвата профиля".into(),
            ));
        }
        self.telegram.proxy.validate()?;
        if self.telegram.manual_pause_secs == 0 {
            return Err(CoreError::Config(
                "telegram.manual_pause_secs должен быть > 0".into(),
            ));
        }
        if self.telegram.boundary_cooldown_secs == 0 {
            return Err(CoreError::Config(
                "telegram.boundary_cooldown_secs должен быть > 0".into(),
            ));
        }
        if self.telegram.enabled {
            if !self.telegram.userbot_enabled && !self.telegram.bot_api_enabled {
                return Err(CoreError::Config(
                    "telegram.enabled = true, но отключены оба контура (userbot_enabled = false и bot_api_enabled = false)".into(),
                ));
            }
            if self.telegram.userbot_enabled && self.telegram.session_db_path.trim().is_empty() {
                return Err(CoreError::Config(
                    "telegram.session_db_path не может быть пустым при userbot_enabled = true"
                        .into(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.example.toml")
    }

    #[test]
    fn example_config_loads_and_validates() {
        let cfg =
            AppConfig::load(&example_path()).expect("config.example.toml должен валидироваться");
        assert_eq!(cfg.llm.host, "127.0.0.1");
        assert_eq!(cfg.llm.port, 11440);
        assert_eq!(cfg.llm.chat_endpoint, "/v1/chat/completions");
        assert!(cfg.llm.chat_url().ends_with("/v1/chat/completions"));
        assert_eq!(cfg.llm.slot_ctx_tokens, 65536);
        assert!((cfg.llm.compaction_threshold_ratio - 0.75).abs() < f32::EPSILON);
        assert_eq!(cfg.memory.bge.vector_dim, 1024);
        assert!(cfg.identity_linker.auto_link_threshold >= 0.92);
    }

    #[test]
    fn compaction_defaults_apply_when_fields_omitted() {
        let raw = std::fs::read_to_string(example_path()).expect("read example config");
        let stripped = raw
            .lines()
            .filter(|line| {
                let trimmed = line.trim_start();
                !trimmed.starts_with("slot_ctx_tokens")
                    && !trimmed.starts_with("compaction_threshold_ratio")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let cfg: AppConfig = toml::from_str(&stripped).expect("parse config without new fields");
        cfg.validate().expect("defaults must validate");
        assert_eq!(cfg.llm.slot_ctx_tokens, 8192);
        assert!((cfg.llm.compaction_threshold_ratio - 0.75).abs() < f32::EPSILON);
    }

    #[test]
    fn rejects_invalid_compaction_settings() {
        let mut cfg = AppConfig::load(&example_path()).expect("load example config");
        cfg.llm.slot_ctx_tokens = 0;
        assert!(cfg.validate().is_err());

        cfg.llm.slot_ctx_tokens = 8192;
        for ratio in [0.0, 1.5, -0.1, f32::NAN] {
            cfg.llm.compaction_threshold_ratio = ratio;
            assert!(cfg.validate().is_err(), "ratio {ratio} должен отклоняться");
        }
        cfg.llm.compaction_threshold_ratio = 1.0;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn telegram_secrets_are_referenced_by_env_names_only() {
        let cfg = AppConfig::load(&example_path()).expect("load example config");
        assert!(cfg.owner.canonical_person_id.is_empty());
        assert_eq!(cfg.owner.telegram_user_id, 0);
        assert_eq!(
            cfg.telegram.bot_token_env.as_deref(),
            Some("TELEGRAM_BOT_TOKEN")
        );
        assert_eq!(cfg.telegram.api_id_env.as_deref(), Some("TELEGRAM_API_ID"));
        assert_eq!(
            cfg.telegram.api_hash_env.as_deref(),
            Some("TELEGRAM_API_HASH")
        );
        assert_eq!(cfg.telegram.phone_env.as_deref(), Some("TELEGRAM_PHONE"));
        assert_eq!(cfg.telegram.manual_pause_secs, 300);
        assert_eq!(cfg.telegram.boundary_cooldown_secs, 1800);
    }

    #[test]
    fn owner_and_telegram_defaults_apply_when_fields_omitted() {
        let raw = std::fs::read_to_string(example_path()).expect("read example config");
        let stripped = raw
            .lines()
            .filter(|line| {
                let trimmed = line.trim_start();
                !trimmed.starts_with("[owner]")
                    && !trimmed.starts_with("canonical_person_id")
                    && !trimmed.starts_with("telegram_user_id")
                    && !trimmed.starts_with("bot_token_env")
                    && !trimmed.starts_with("api_id_env")
                    && !trimmed.starts_with("api_hash_env")
                    && !trimmed.starts_with("phone_env")
                    && !trimmed.starts_with("manual_pause_secs")
                    && !trimmed.starts_with("boundary_cooldown_secs")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let cfg: AppConfig = toml::from_str(&stripped).expect("parse config without owner fields");
        cfg.validate().expect("defaults must validate");
        assert!(cfg.owner.canonical_person_id.is_empty());
        assert_eq!(cfg.telegram.manual_pause_secs, 300);
        assert_eq!(cfg.telegram.boundary_cooldown_secs, 1800);
    }

    #[test]
    fn telegram_proxy_defaults_and_example() {
        let raw = std::fs::read_to_string(example_path()).expect("read example config");
        let cfg: AppConfig = toml::from_str(&raw).expect("parse example config");
        cfg.validate().expect("example config must validate");
        let proxy = &cfg.telegram.proxy;
        assert_eq!(proxy.mode, TelegramProxyMode::AutoCascade);
        assert_eq!(proxy.host, "127.0.0.1");
        assert_eq!(proxy.port, 1080);
        assert_eq!(proxy.endpoint, "/apiws");
        assert_eq!(proxy.connect_timeout_ms, 2500);
        assert_eq!(proxy.request_timeout_secs, 20);
        assert_eq!(proxy.max_fast_reconnect_attempts, 5);
        assert_eq!(proxy.offline_retry_interval_secs, 1800);
        assert_eq!(proxy.scan_socks5_ports, vec![1080, 10808, 2080, 7890]);
        assert_eq!(proxy.tor_ports, vec![9050, 9150]);
        assert!(proxy.allow_tor_fallback);
        assert!(proxy.apply_to_bot_api);
        assert_eq!(
            proxy.socks5_uri().expect("socks5 uri"),
            "socks5://127.0.0.1:1080"
        );
    }

    #[test]
    fn telegram_proxy_uri_includes_credentials_from_env() {
        let proxy = TelegramProxyConfig {
            username: Some("user name".to_string()),
            password_env: Some("PCP_TEST_PROXY_PASSWORD".to_string()),
            ..Default::default()
        };
        // SAFETY: тест не запускает другие потоки, читающие эту переменную.
        unsafe { std::env::set_var("PCP_TEST_PROXY_PASSWORD", "p@ss:word") };
        let uri = proxy.socks5_uri().expect("socks5 uri with credentials");
        unsafe { std::env::remove_var("PCP_TEST_PROXY_PASSWORD") };
        assert_eq!(uri, "socks5://user%20name:p%40ss%3Aword@127.0.0.1:1080");
        assert_eq!(proxy.resolve_password().as_deref(), None);
    }

    #[test]
    fn telegram_proxy_validation_rejects_bad_values() {
        let raw = std::fs::read_to_string(example_path()).expect("read example config");
        let mut cfg: AppConfig = toml::from_str(&raw).expect("parse example config");
        cfg.telegram.proxy.host = "http://127.0.0.1".into();
        assert!(cfg.validate().is_err());
        cfg.telegram.proxy.host = "127.0.0.1".into();
        cfg.telegram.proxy.port = 0;
        assert!(cfg.validate().is_err());
        cfg.telegram.proxy.port = 1080;
        cfg.telegram.proxy.endpoint = "apiws".into();
        assert!(cfg.validate().is_err());
        cfg.telegram.proxy.endpoint = "/apiws".into();
        cfg.telegram.proxy.max_fast_reconnect_attempts = 0;
        assert!(cfg.validate().is_err());
        cfg.telegram.proxy.max_fast_reconnect_attempts = 5;
        cfg.telegram.proxy.offline_retry_interval_secs = 30;
        assert!(cfg.validate().is_err());
    }
}
