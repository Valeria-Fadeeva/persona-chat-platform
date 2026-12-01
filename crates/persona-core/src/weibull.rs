// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Типизированная память: кривые затухания Вейбулла `W(t) = exp(-(t / eta)^k)`,
//! шкала достоверности источников (`VeracityWeight`) и конечный автомат `Commitment`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryType {
    Profile,
    Relationship,
    Preference,
    Fact,
    Event,
    Context,
    Commitment,
}

impl MemoryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Relationship => "relationship",
            Self::Preference => "preference",
            Self::Fact => "fact",
            Self::Event => "event",
            Self::Context => "context",
            Self::Commitment => "commitment",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "profile" => Self::Profile,
            "relationship" => Self::Relationship,
            "preference" => Self::Preference,
            "event" => Self::Event,
            "context" => Self::Context,
            "commitment" => Self::Commitment,
            _ => Self::Fact,
        }
    }

    /// Параметры кривой Вейбулла `(k, eta_hours)` из SPEC.md.
    /// Для `Commitment` возвращает `None` (живёт по конечному автомату статусов).
    pub fn weibull_params(self) -> Option<(f64, f64)> {
        match self {
            Self::Profile | Self::Relationship => Some((0.30, 8760.0)),
            Self::Preference => Some((0.40, 4380.0)),
            Self::Fact => Some((0.80, 720.0)),
            Self::Event => Some((0.85, 480.0)),
            Self::Context => Some((0.90, 168.0)),
            Self::Commitment => None,
        }
    }

    /// Коэффициент актуальности записи возрастом `age_hours` часов (`0.0..=1.0`).
    pub fn retention_weight(self, age_hours: f64, is_open_commitment: bool) -> f64 {
        let t = age_hours.max(0.0);
        match self.weibull_params() {
            Some((k, eta)) => (-(t / eta).powf(k)).exp(),
            None => {
                if is_open_commitment {
                    1.25 // Открытые обязательства имеют наивысший приоритет
                } else {
                    0.15
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Veracity {
    Stated,
    Inferred,
    Imported,
    Unknown,
}

impl Veracity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stated => "stated",
            Self::Inferred => "inferred",
            Self::Imported => "imported",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "stated" => Self::Stated,
            "inferred" => Self::Inferred,
            "imported" => Self::Imported,
            _ => Self::Unknown,
        }
    }

    /// Вес достоверности источника из SPEC.md.
    pub fn weight(self) -> f64 {
        match self {
            Self::Stated => 1.0,
            Self::Inferred => 0.75,
            Self::Imported => 0.65,
            Self::Unknown => 0.40,
        }
    }
}

/// Итоговый ранг элемента памяти при выборке в `recall`.
pub fn compute_memory_rank(
    mem_type: MemoryType,
    veracity: Veracity,
    confidence: f64,
    age_hours: f64,
    is_open_commitment: bool,
) -> f64 {
    let decay = mem_type.retention_weight(age_hours, is_open_commitment);
    decay * veracity.weight() * confidence.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_decays_much_slower_than_context() {
        let age_30_days = 24.0 * 30.0;
        let w_profile = MemoryType::Profile.retention_weight(age_30_days, false);
        let w_context = MemoryType::Context.retention_weight(age_30_days, false);
        assert!(w_profile > 0.55);
        assert!(w_context < 0.05);
    }

    #[test]
    fn open_commitment_outranks_regular_facts() {
        let r_commit =
            compute_memory_rank(MemoryType::Commitment, Veracity::Stated, 1.0, 48.0, true);
        let r_fact = compute_memory_rank(MemoryType::Fact, Veracity::Stated, 1.0, 48.0, false);
        assert!(r_commit > r_fact);
    }
}
