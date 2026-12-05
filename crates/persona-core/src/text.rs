// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Безопасные усечения строк по границам символов (без паники на multi-byte UTF-8).

use std::borrow::Cow;

/// Урезать строку до `max_chars` символов, добавив «…» только при реальной обрезке.
pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> Cow<'_, str> {
    if text.chars().count() <= max_chars {
        return Cow::Borrowed(text);
    }
    if max_chars == 0 {
        return Cow::Owned(String::new());
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_stays_borrowed() {
        assert!(matches!(truncate_chars("привет", 10), Cow::Borrowed(_)));
    }

    #[test]
    fn truncates_on_utf8_boundaries() {
        let text = "а".repeat(20);
        let short = truncate_chars(&text, 5);
        assert_eq!(short, "аааа…");
        assert_eq!(short.chars().count(), 5);
    }

    #[test]
    fn zero_limit_returns_empty() {
        assert_eq!(truncate_chars("abc", 0), "");
    }
}
