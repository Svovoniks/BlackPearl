//! Local suggestions for My Camera. Only prefix completions can drive
//! a search before the user accepts them. Spelling changes are explicit.
use flate2::read::GzDecoder;
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    ops::Bound::{Included, Unbounded},
    sync::LazyLock,
};
use unicode_segmentation::UnicodeSegmentation;

// FrequencyWords 2018, see THIRD-PARTY-NOTICES.md and scripts/camera-search/spelling.py.
// The first spelling in frequency order wins ties. No query history is stored.
static WORDS: LazyLock<BTreeMap<Box<str>, usize>> = LazyLock::new(|| {
    let mut list = String::new();
    GzDecoder::new(&include_bytes!("words.gz")[..])
        .read_to_string(&mut list)
        .expect("embedded spelling dictionary");
    list.lines()
        .enumerate()
        .map(|(i, w)| (w.into(), i))
        .collect()
});

// Dialogue frequency alone favors words like "травма" over "трава".
// Give common photo subjects priority, then use the dictionary's ranking.
static SUBJECTS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| include_str!("subjects.txt").split_whitespace().collect());

#[derive(Default, Clone, Debug, PartialEq)]
pub(crate) enum Suggestions {
    #[default]
    None,
    Correction(String),
    Completions(Vec<String>),
}

impl Suggestions {
    pub fn automatic(&self) -> Option<&str> {
        match self {
            Self::Completions(items) => items.first().map(String::as_str),
            _ => None,
        }
    }

    pub fn choices(&self) -> &[String] {
        match self {
            Self::None => &[],
            Self::Correction(text) => std::slice::from_ref(text),
            Self::Completions(items) => items,
        }
    }
}

fn completions(word: &str) -> Vec<&'static str> {
    if SUBJECTS.contains(word) || super::people::Subject::parse(word).is_some() {
        return Vec::new();
    }
    let mut options: Vec<_> = WORDS
        .range::<str, _>((Included(word), Unbounded))
        .take_while(|(key, _)| key.starts_with(word))
        .filter(|(key, _)| key.as_ref() != word)
        .map(|(key, &rank)| (!SUBJECTS.contains(key.as_ref()), rank, key.as_ref()))
        .collect();
    options.sort_unstable();
    // Some fragments ("gras", "peop") are themselves uncommon dictionary
    // entries. Only expand a known word for a more frequent photo subject.
    if let Some(&exact) = WORDS.get(word)
        && !options
            .first()
            .is_some_and(|&(other, rank, _)| !other && rank < exact)
    {
        return Vec::new();
    }
    options
        .into_iter()
        .take(3)
        .map(|(_, _, word)| word)
        .collect()
}

fn with_case(input: &str, word: &str) -> String {
    if input.chars().all(char::is_uppercase) {
        word.to_uppercase()
    } else if input.starts_with(char::is_uppercase) {
        let mut chars = word.chars();
        format!("{}{}", chars.next().unwrap().to_uppercase(), chars.as_str())
    } else {
        word.to_owned()
    }
}

fn correction(word: &str, completions: &[&str]) -> Option<&'static str> {
    if WORDS.contains_key(word) {
        return None;
    }
    let alphabet = if word.bytes().all(|c| c.is_ascii_lowercase()) {
        "abcdefghijklmnopqrstuvwxyz"
    } else if word.chars().all(|c| matches!(c, 'а'..='я' | 'ё')) {
        "абвгдеёжзийклмнопрстуфхцчшщъыьэюя"
    } else {
        return None;
    };
    let mut chars: Vec<_> = word.chars().collect();
    let mut best = None;
    let mut text = String::with_capacity(word.len() + 2);
    let mut check = |candidate: &[char], priority: u8| {
        text.clear();
        text.extend(candidate);
        if let Some((spelling, &rank)) = WORDS.get_key_value(text.as_str())
            && best.is_none_or(|(p, r, _)| (priority, rank) < (p, r))
        {
            best = Some((priority, rank, spelling.as_ref()));
        }
    };
    // A transposition preserves all the letters. Prefer it over a guess
    // involving a different letter, especially for short words like "cat".
    for i in 1..chars.len() {
        chars.swap(i - 1, i);
        check(&chars, 0);
        chars.swap(i - 1, i);
    }
    if chars.len() >= 4 {
        for i in 0..chars.len() {
            let removed = chars.remove(i);
            let doubled = i > 0 && removed == chars[i - 1];
            check(&chars, u8::from(!doubled));
            chars.insert(i, removed);
            for c in alphabet.chars() {
                chars[i] = c;
                check(&chars, 1);
                chars[i] = removed;
                // Appending letters is handled by prefix completion.
                if i > 0 {
                    chars.insert(i, c);
                    check(&chars, 1);
                    chars.remove(i);
                }
            }
        }
    }
    let (priority, rank, spelling) = best?;
    // Preserve strong typos such as "gril" → "girl" even though "grill"
    // starts with the same letters. Never search that correction implicitly.
    if let Some(&top) = completions.first()
        && (chars.len() == 3 || priority != 0 || rank >= WORDS[top])
    {
        return None;
    }
    Some(spelling)
}

pub(crate) fn check(query: &str) -> Suggestions {
    if query.is_empty()
        || query.len() > 256
        || query.contains(['_', '/', '\\', '@', '.'])
        || !super::description(query)
    {
        return Suggestions::None;
    }
    let mut result = String::new();
    let mut start = 0;
    for (offset, input) in query.unicode_word_indices().take(16) {
        if !(3..=24).contains(&input.chars().count()) || !input.chars().all(char::is_alphabetic) {
            continue;
        }
        let word = input.to_lowercase();
        let choices = if offset + input.len() == query.len() {
            completions(&word)
        } else {
            Vec::new()
        };
        if let Some(replacement) = correction(&word, &choices) {
            result.push_str(&query[start..offset]);
            result.push_str(&with_case(input, replacement));
            start = offset + input.len();
        } else if !choices.is_empty() {
            // Keep the rest of the typed description verbatim, including
            // any earlier word that might have a spelling correction.
            return Suggestions::Completions(
                choices
                    .into_iter()
                    .map(|choice| format!("{}{}", &query[..offset], with_case(input, choice)))
                    .collect(),
            );
        }
    }
    if start == 0 {
        return Suggestions::None;
    }
    result.push_str(&query[start..]);
    Suggestions::Correction(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spelling_corrections_require_acceptance() {
        for (input, expected) in [
            ("Persno", "Person"),
            ("gril", "girl"),
            ("caat", "cat"),
            ("a documnt on the  tabel", "a document on the  table"),
            ("GRASS and cta", "GRASS and cat"),
            ("челвоек, собкаа", "человек, собака"),
            ("ДОКУМЕТН", "ДОКУМЕНТ"),
            ("girl on grsas", "girl on grass"),
        ] {
            assert_eq!(
                check(input),
                Suggestions::Correction(expected.to_owned()),
                "{input}"
            );
        }
        for word in [
            "dog on grass",
            "девочка на траве",
            "person",
            "girl",
            "cat",
            "dog",
            "man",
            "grass",
            "rain",
            "gravel",
            "люди",
            "personne",
            "pers.jpg",
            "pers_02",
            "VID_41",
            "IMG_1234",
            "pictuer.jpg",
            "1234",
            "猫",
            "ж",
            "",
        ] {
            assert_eq!(check(word), Suggestions::None, "{word}");
        }
    }

    #[test]
    fn completes_only_the_final_word_and_preserves_the_typed_phrase() {
        for (input, expected) in [
            ("pers", "person"),
            ("Peop", "People"),
            ("GIR", "GIRL"),
            ("coff", "coffee"),
            ("a dog on  gras", "a dog on  grass"),
            ("a red docum", "a red document"),
            ("Челов", "Человек"),
            ("дож", "дождь"),
            ("зелёная трав", "зелёная трава"),
            ("a wihte dog on gras", "a wihte dog on grass"),
            ("rainbo", "rainbow"),
        ] {
            let suggestions = check(input);
            assert_eq!(suggestions.automatic(), Some(expected), "{input}");
            assert_eq!(suggestions.choices()[0], expected);
            assert!(suggestions.choices().len() <= 3);
        }
        assert_eq!(
            check("pers").choices(),
            ["person", "personal", "personally"]
        );
        assert_eq!(check("persno").automatic(), None);
        assert_eq!(check("pe").automatic(), None);
        assert_eq!(check("pers on the beach").automatic(), None);
    }
}
