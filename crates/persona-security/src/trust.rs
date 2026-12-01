// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Уровень 6 — Поведенческий антифрод (Behavioral Biometrics & Timing Analysis):
//! проверка honeypot-полей, интервалов между сообщениями, tarpit-задержки при низком
//! `trust_score` и динамического усложнения PoW.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustAction {
    Allow,
    Tarpit(Duration),
    Ban,
}

/// Проверить заполнение скрытого honeypot-поля (боты часто автозаполняют все поля формы).
pub fn check_honeypot(honeypot_value: Option<&str>) -> bool {
    honeypot_value.is_some_and(|v| !v.trim().is_empty())
}

/// Оценить подозрительно быструю отправку длинного текста (мгновенный copy-paste скрипт).
pub fn is_inhuman_typing_speed(char_count: usize, elapsed_since_last_ms: u64) -> bool {
    char_count > 120 && elapsed_since_last_ms < 450
}

/// Определить действие по текущему значению `trust_score`.
pub fn evaluate_trust_policy(
    trust_score: i32,
    tarpit_threshold: i32,
    ban_threshold: i32,
) -> TrustAction {
    if trust_score < ban_threshold {
        return TrustAction::Ban;
    }
    if trust_score < tarpit_threshold {
        let deficit = (tarpit_threshold - trust_score).max(1) as u64;
        let delay_ms = (deficit * 250).clamp(800, 6000);
        return TrustAction::Tarpit(Duration::from_millis(delay_ms));
    }
    TrustAction::Allow
}

/// Вычислить требуемую сложность PoW (в битах) в зависимости от `trust_score`.
pub fn required_pow_difficulty(
    trust_score: i32,
    default_bits: u8,
    elevated_bits: u8,
    elevated_threshold: i32,
) -> u8 {
    if trust_score < elevated_threshold {
        elevated_bits.max(default_bits)
    } else {
        default_bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_tarpit_ban_and_pow_difficulty() {
        assert_eq!(evaluate_trust_policy(85, 40, 15), TrustAction::Allow);
        assert!(matches!(
            evaluate_trust_policy(30, 40, 15),
            TrustAction::Tarpit(_)
        ));
        assert_eq!(evaluate_trust_policy(10, 40, 15), TrustAction::Ban);

        assert_eq!(required_pow_difficulty(90, 16, 20, 70), 16);
        assert_eq!(required_pow_difficulty(55, 16, 20, 70), 20);
        assert!(check_honeypot(Some("spam@bot.ru")));
        assert!(!check_honeypot(Some("   ")));
    }
}
