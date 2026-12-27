//! What is typed in the search, and which paths it finds.

use std::iter;

use unicode_normalization::UnicodeNormalization;

pub struct Query {
    /// As they're compared.
    words: Vec<String>,
    /// The letters and digits of each word.
    letters: Vec<Vec<char>>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let text = comparable(text);
        let words: Vec<_> = text.split_whitespace().map(str::to_owned).collect();
        let letters = |word: &String| {
            let letters = word.chars();
            letters.filter(|letter| letter.is_alphanumeric()).collect()
        };
        let letters = words.iter().map(letters).collect();
        Self { words, letters }
    }

    /// Tells which files in a folder have every word in their path, as it's typed. The names of the
    /// files can also be paths, as in the folder "".
    pub fn typed_in(&self, folder: &str) -> impl Fn(&str) -> bool {
        let folder = comparable(folder);
        let words = self.words.iter();
        let missing: Vec<_> = words.filter(|word| !folder.contains(*word)).collect();
        move |name| {
            let name = comparable(name);
            let is_across =
                |word: &str| word.contains('/') && format!("{folder}{name}").contains(word);
            let mut missing = missing.iter();
            missing.all(|word| name.contains(*word) || is_across(word))
        }
    }

    /// Tells which files in a folder have a path that every word can be joined from.
    pub fn joined_in(&self, folder: &str) -> impl Fn(&str) -> bool {
        let start = |word: &Vec<char>| join(word, vec![0], folder);
        let starts: Vec<_> = self.letters.iter().map(start).collect();
        move |name| {
            let mut words = self.letters.iter().zip(&starts);
            words.all(|(word, start)| {
                !word.is_empty() && join(word, start.clone(), name).contains(&word.len())
            })
        }
    }

    /// Whether one of the words is in a file's name.
    pub fn is_partly_in(&self, name: &str) -> bool {
        let name = comparable(name);
        self.words.iter().any(|word| name.contains(word))
    }
}

/// Text as it's compared in a search. Some file systems keep "é" and Hangul as several letters,
/// which typed text never matches.
pub fn comparable(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfc().collect::<String>().to_lowercase()
}

/// The words in a path, such as "api", "cart", "Summary" and "2" in "api/cartSummary2".
fn words_of(path: &str) -> impl Iterator<Item = &str> {
    let mut rest = path;
    iter::from_fn(move || {
        rest = &rest[rest.find(char::is_alphanumeric)?..];
        let mut last = ' ';
        let is_end = |next: char| {
            let is_new = !next.is_alphanumeric()
                || next.is_uppercase() && last.is_lowercase()
                || next.is_numeric() && last.is_alphabetic();
            last = next;
            is_new
        };
        let end = rest.find(is_end).unwrap_or(rest.len());
        let word;
        (word, rest) = rest.split_at(end);
        Some(word)
    })
}

/// Splits a typed word into pieces that each start a word in the path, such as "apicart" for
/// "api/src/cart.py". `found` has how many letters have their pieces so far, in every way that they
/// can be split, and the path goes on from there.
fn join(typed: &[char], mut found: Vec<usize>, path: &str) -> Vec<usize> {
    for word in words_of(path) {
        for index in 0..found.len() {
            let start = found[index];
            let letters = word.chars().flat_map(char::to_lowercase);
            let pairs = letters.zip(&typed[start..]);
            let same = pairs.take_while(|(a, b)| a == *b).count();
            // With pieces of one letter, nearly anything would find something.
            let least = word.chars().take(2).count();
            for end in start + least..=start + same {
                if !found.contains(&end) {
                    found.push(end);
                }
            }
        }
    }
    found
}
