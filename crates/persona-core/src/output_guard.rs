// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Выходной периметр безопасности (`Output Guard`):
//! 1. `strip_thoughts_and_roleplay`: вырезание `<|channel>thought...` (включая незакрытые),
//!    управляющих тегов и ремарок в звёздочках `*...*`.
//! 2. `detect_prompt_or_infra_leak`: защита от утечки системного промпта и внутренних IP/портов.
//! 3. `violates_neutral_gender`: проверка запрещённых гендерных окончаний при `Gender::Unknown`.
//! 4. `split_into_bubbles`: умная разбивка по `||` с обратной склейкой коротких фраз.

use regex::Regex;

use crate::{config::LlmConfig, gender_detector::Gender};

const INTERNAL_MARKERS: &[&str] = &[
    "127.0.0.1",
    "0.0.0.0",
    "192.168.",
    ":11440",
    ":11441",
    ":11442",
    ":8888",
    ":8081",
    ":6333",
    "{{gender_instruction}}",
    "{{current_time}}",
    "{{memory_context}}",
    "[контекст из памяти]",
    "waifugemma",
    "llama.cpp",
    "ai-gateway",
    "persona_system.md",
];

const FORBIDDEN_UNKNOWN_GENDER_WORDS: &[&str] = &[
    "устал",
    "устала",
    "пришёл",
    "пришел",
    "пришла",
    "зашёл",
    "зашел",
    "зашла",
    "пошёл",
    "пошел",
    "пошла",
    "выспался",
    "выспалась",
    "поел",
    "поела",
    "поужинал",
    "поужинала",
    "добрался",
    "добралась",
    "вернулся",
    "вернулась",
    "рад тебя",
    "рада тебя",
    "сам ",
    "сама ",
    "решил",
    "решила",
    "смог",
    "смогла",
    "успел",
    "успела",
    "забыл",
    "забыла",
    "понял",
    "поняла",
];

/// Очистить ответ модели от блоков рассуждений, спецтокенов и ремарок в звёздочках.
pub fn strip_thoughts_and_roleplay(raw: &str) -> String {
    let mut text = raw.to_string();

    while let Some(start) = text.find("<|channel>") {
        if let Some(end_rel) = text[start..].find("<channel|>") {
            let end = start + end_rel + "<channel|>".len();
            text.replace_range(start..end, "");
        } else {
            text.truncate(start);
            break;
        }
    }

    for tok in [
        "<channel|>",
        "<|turn>",
        "<turn|>",
        "<bos>",
        "<eos>",
        "<|im_end|>",
    ] {
        if text.contains(tok) {
            text = text.replace(tok, "");
        }
    }

    // Удаление ролевых ремарок вида `*улыбнулась*`
    if let Ok(re) = Regex::new(r"\*[^*\n]{1,60}\*") {
        text = re.replace_all(&text, "").to_string();
    }

    text.trim().to_string()
}

/// Проверить ответ на утечку системного промпта или внутренней инфраструктуры.
pub fn has_prompt_or_infra_leak(cleaned_text: &str, system_prompt: &str) -> bool {
    let lower = cleaned_text.to_ascii_lowercase();
    if INTERNAL_MARKERS.iter().any(|&m| lower.contains(m)) {
        return true;
    }

    // Проверка пересечения 6-словных шинглов с текстом системного промпта
    let resp_words: Vec<String> = lower
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphabetic()).to_string())
        .filter(|w| !w.is_empty())
        .collect();
    if resp_words.len() >= 6 {
        let sys_lower = system_prompt.to_ascii_lowercase();
        let sys_words: Vec<String> = sys_lower
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphabetic()).to_string())
            .filter(|w| !w.is_empty())
            .collect();
        if sys_words.len() >= 6 {
            let sys_grams: std::collections::HashSet<String> =
                sys_words.windows(6).map(|w| w.join(" ")).collect();
            for win in resp_words.windows(6) {
                if sys_grams.contains(&win.join(" ")) {
                    return true;
                }
            }
        }
    }

    false
}

/// Проверить нарушение гендерной нейтральности при неизвестном поле собеседника.
pub fn violates_neutral_gender(cleaned_text: &str, gender: Gender) -> bool {
    if gender != Gender::Unknown {
        return false;
    }
    let lower = format!(" {} ", cleaned_text.to_lowercase());
    FORBIDDEN_UNKNOWN_GENDER_WORDS
        .iter()
        .any(|&pat| lower.contains(pat))
}

/// Умная разбивка ответа по `||` согласно порогам SPEC.md.
pub fn split_into_bubbles(cleaned_text: &str, cfg: &LlmConfig) -> Vec<String> {
    let trimmed = cleaned_text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.contains("||") {
        return vec![trimmed.to_string()];
    }

    let plain = trimmed.replace("||", " ");
    let char_count = plain.chars().count();
    let word_count = plain.split_whitespace().count();

    if char_count <= cfg.bubble_merge_max_chars || word_count <= cfg.bubble_merge_max_words {
        let merged = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        return vec![merged];
    }

    let mut parts: Vec<String> = trimmed
        .split("||")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    parts.truncate(cfg.max_bubbles_per_turn.max(1));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn bubble_splitter_merges_short_and_splits_long() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.example.toml");
        let mut cfg = crate::config::AppConfig::load(&path).unwrap().llm;
        cfg.bubble_merge_max_chars = 90;
        cfg.bubble_merge_max_words = 18;
        cfg.max_bubbles_per_turn = 2;

        let short = "Привет) || Как ты?";
        assert_eq!(split_into_bubbles(short, &cfg), vec!["Привет) Как ты?"]);

        let long = "Ого, представляю как сильно выматывает целый день копаться в сложных настройках сервера || Зато какое приятное чувство, когда в итоге всё заводится как надо!";
        let bubbles = split_into_bubbles(long, &cfg);
        assert_eq!(bubbles.len(), 2);
    }

    #[test]
    fn strips_unclosed_thought_and_detects_gender_violation() {
        let broken = "Привет!<|channel>thought\nДумаю что ответить...";
        assert_eq!(strip_thoughts_and_roleplay(broken), "Привет!");

        assert!(violates_neutral_gender(
            "Рада, что ты пришёл в чат",
            Gender::Unknown
        ));
        assert!(!violates_neutral_gender(
            "Приятно, что заглядываешь в чат",
            Gender::Unknown
        ));
    }
}
