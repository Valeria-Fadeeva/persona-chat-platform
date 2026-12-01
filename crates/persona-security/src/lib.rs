// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! `persona-security` — 9-уровневая система защиты и антифрода:
//! Input Guard (Unicode NFC, zero-width/BiDi, спецтокены Gemma/ChatML, anti-Base64,
//! детектор инъекций), PoW-капча (SHA-256 Hashcash), криптографические сессии,
//! CSRF/Origin guard, многоуровневый rate-limiting и поведенческий скоринг.

pub mod error;
pub mod input_guard;
pub mod middleware;
pub mod pow;
pub mod rate_limit;
pub mod session;
pub mod trust;
