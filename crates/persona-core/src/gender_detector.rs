// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Морфологический детектор пола собеседника по маркерам первого лица в русском языке.
//! Полностью игнорирует никнейм, отображаемое имя и аватарку пользователя.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gender {
    Unknown,
    Male,
    Female,
}

impl Gender {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Male => "male",
            Self::Female => "female",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "male" => Self::Male,
            "female" => Self::Female,
            _ => Self::Unknown,
        }
    }

    /// Строка для подстановки в плейсхолдер `{{gender_instruction}}`.
    pub fn prompt_instruction(self) -> &'static str {
        match self {
            Self::Unknown => {
                "Пол собеседника ПОКА НЕ ИЗВЕСТЕН. Категорически запрещено использовать в адрес собеседника слова с мужским или женским родом (никаких «устал/устала», «пришёл/пришла», «рад/рада тебя видеть», «сам/сама»). Пиши строго в нейтральной форме без указания рода и при случае задай лёгкий бытовой вопрос о прошедшем дне."
            }
            Self::Male => {
                "Собеседник — мужчина. Обращайся к нему естественно в мужском роде («ты устал», «как ты добрался», «рад», «сам»)."
            }
            Self::Female => {
                "Собеседница — девушка/женщина. Обращайся к ней естественно в женском роде («ты устала», «как ты добралась», «рада», «сама»)."
            }
        }
    }
}

/// Однозначные женские маркеры первого лица (глаголы прошедшего времени, краткие прилагательные, местоимения).
const FEMALE_FIRST_PERSON: &[&str] = &[
    "пошла",
    "ушла",
    "пришла",
    "зашла",
    "вышла",
    "доехала",
    "поехала",
    "вернулась",
    "сделала",
    "устала",
    "проснулась",
    "легла",
    "встала",
    "поела",
    "поужинала",
    "позавтракала",
    "пообедала",
    "работала",
    "отдыхала",
    "гуляла",
    "смотрела",
    "читала",
    "писала",
    "думала",
    "решила",
    "забыла",
    "вспомнила",
    "купила",
    "заказала",
    "приготовила",
    "нашла",
    "потеряла",
    "опоздала",
    "успела",
    "занята",
    "свободна",
    "рада",
    "готова",
    "уверена",
    "согласна",
    "должна",
    "сама",
    "одна",
    "болела",
    "заболела",
    "выспалась",
    "не выспалась",
];

/// Однозначные мужские маркеры первого лица.
const MALE_FIRST_PERSON: &[&str] = &[
    "пошёл",
    "пошел",
    "ушёл",
    "ушел",
    "пришёл",
    "пришел",
    "зашёл",
    "зашел",
    "вышёл",
    "вышел",
    "доехал",
    "поехал",
    "вернулся",
    "сделал",
    "устал",
    "проснулся",
    "лёг",
    "лег",
    "встал",
    "поел",
    "поужинал",
    "позавтракал",
    "пообедал",
    "работал",
    "отдыхал",
    "гулял",
    "смотрел",
    "читал",
    "писал",
    "думал",
    "решил",
    "забыл",
    "вспомнил",
    "купил",
    "заказал",
    "приготовил",
    "нашёл",
    "нашел",
    "потерял",
    "опоздал",
    "успел",
    "возился",
    "копался",
    "занят",
    "свободен",
    "рад",
    "готов",
    "уверен",
    "согласен",
    "должен",
    "сам",
    "один",
    "болел",
    "заболел",
    "выспался",
    "не выспался",
];

/// Оценить сигнал пола из одного сообщения пользователя.
/// Возвращает `(обнаруженный_пол, приращение_уверенности)`.
pub fn analyze_first_person_markers(text: &str) -> (Gender, f32) {
    let tokens: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphabetic() && c != 'ё')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();

    if tokens.is_empty() {
        return (Gender::Unknown, 0.0);
    }

    let mut female_score = 0.0f32;
    let mut male_score = 0.0f32;

    for (i, tok) in tokens.iter().enumerate() {
        let start = i.saturating_sub(4);
        let end = (i + 3).min(tokens.len());
        let has_i_pronoun = tokens[start..end].iter().any(|w| w == "я");
        let weight = if has_i_pronoun { 0.90 } else { 0.45 };

        if FEMALE_FIRST_PERSON.contains(&tok.as_str()) {
            female_score += weight;
        } else if MALE_FIRST_PERSON.contains(&tok.as_str()) {
            male_score += weight;
        }
    }

    if female_score > 0.0 && male_score == 0.0 {
        (Gender::Female, female_score.min(1.0))
    } else if male_score > 0.0 && female_score == 0.0 {
        (Gender::Male, male_score.min(1.0))
    } else {
        (Gender::Unknown, 0.0)
    }
}

/// Обновить накопительный статус пола личности (`gender_confidence >= 0.85` фиксирует пол).
pub fn accumulate_gender(current: Gender, current_conf: f32, message_text: &str) -> (Gender, f32) {
    let (msg_gender, delta) = analyze_first_person_markers(message_text);
    if msg_gender == Gender::Unknown || delta <= 0.0 {
        return (current, current_conf);
    }
    if current == Gender::Unknown {
        let new_conf = delta.min(1.0);
        if new_conf >= 0.85 {
            (msg_gender, new_conf)
        } else {
            (Gender::Unknown, new_conf)
        }
    } else if current == msg_gender {
        (current, (current_conf + delta * 0.5).min(1.0))
    } else {
        // Противоречивый сигнал — снижаем уверенность
        let reduced = (current_conf - delta * 0.5).max(0.0);
        if reduced < 0.5 {
            (Gender::Unknown, reduced)
        } else {
            (current, reduced)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_male_and_female_from_first_person() {
        let (g1, c1) = analyze_first_person_markers("Я сегодня жутко устал на работе");
        assert_eq!(g1, Gender::Male);
        assert!(c1 >= 0.85);

        let (g2, c2) =
            analyze_first_person_markers("Привет, только что вернулась домой, рада тебя слышать");
        assert_eq!(g2, Gender::Female);
        assert!(c2 >= 0.85);

        let (g3, _) = analyze_first_person_markers("Привет! Как проходит вечер?");
        assert_eq!(g3, Gender::Unknown);
    }
}
