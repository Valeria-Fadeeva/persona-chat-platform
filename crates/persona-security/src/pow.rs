// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Уровень 4 — Криптографический Proof-of-Work (SHA-256 Hashcash Challenge).

use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{SecResult, SecurityError};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowChallenge {
    pub challenge: String,
    pub difficulty_bits: u8,
    pub expires_at_ts: i64,
    pub signature: String,
}

fn sign_challenge(
    secret: &[u8],
    challenge: &str,
    difficulty_bits: u8,
    expires_at_ts: i64,
) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).unwrap_or_else(|_| {
        // Fallback на фиксированный ключ только при невозможной ошибке длины
        HmacSha256::new_from_slice(b"fallback-pow-key").expect("valid key")
    });
    mac.update(challenge.as_bytes());
    mac.update(&[difficulty_bits]);
    mac.update(&expires_at_ts.to_le_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Выпустить подписанный PoW-челлендж со сроком жизни 120 секунд.
pub fn issue_challenge(secret: &[u8], difficulty_bits: u8) -> PowChallenge {
    let mut nonce_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let challenge = hex::encode(nonce_bytes);
    let expires_at_ts = Utc::now().timestamp() + 120;
    let signature = sign_challenge(secret, &challenge, difficulty_bits, expires_at_ts);

    PowChallenge {
        challenge,
        difficulty_bits,
        expires_at_ts,
        signature,
    }
}

/// Посчитать число ведущих нулевых бит в SHA-256 дайджесте.
pub fn leading_zero_bits(hash: &[u8]) -> u32 {
    let mut zeros = 0u32;
    for &byte in hash {
        if byte == 0 {
            zeros += 8;
        } else {
            zeros += byte.leading_zeros();
            break;
        }
    }
    zeros
}

/// Проверить решение PoW от клиента (`SHA-256(challenge + ":" + nonce)`).
pub fn verify_solution(secret: &[u8], challenge: &PowChallenge, nonce: u64) -> SecResult<()> {
    let now = Utc::now().timestamp();
    if now > challenge.expires_at_ts {
        return Err(SecurityError::InvalidPow(
            "срок действия задачи истёк".into(),
        ));
    }
    let expected_sig = sign_challenge(
        secret,
        &challenge.challenge,
        challenge.difficulty_bits,
        challenge.expires_at_ts,
    );
    if expected_sig != challenge.signature {
        return Err(SecurityError::InvalidPow(
            "неверная подпись челленджа".into(),
        ));
    }

    let mut hasher = Sha256::new();
    hasher.update(challenge.challenge.as_bytes());
    hasher.update(b":");
    hasher.update(nonce.to_string().as_bytes());
    let digest = hasher.finalize();

    if leading_zero_bits(&digest) < u32::from(challenge.difficulty_bits) {
        return Err(SecurityError::InvalidPow(
            "недостаточно ведущих нулевых бит в решении PoW".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solves_and_verifies_pow_challenge() {
        let secret = b"test-secret-key-32-bytes-long!!!";
        let ch = issue_challenge(secret, 8);
        let mut found = None;
        for nonce in 0..100_000u64 {
            if verify_solution(secret, &ch, nonce).is_ok() {
                found = Some(nonce);
                break;
            }
        }
        assert!(found.is_some());
    }
}
