//! Texts of the interface. A new language is one more file in `text/` and one more line in `LANGUAGES`.
use std::{collections::HashMap, sync::OnceLock};

use gpui_kit::SharedString;

type Texts = HashMap<String, SharedString>;

const LANGUAGES: [(&str, &str); 2] = [("en", include_str!("../text/en.json")), ("de", include_str!("../text/de.json"))];

fn all() -> &'static [Texts] {
    static ALL: OnceLock<Vec<Texts>> = OnceLock::new();
    ALL.get_or_init(|| LANGUAGES.iter().map(|(_, text)| serde_json::from_str(text).expect("texts are valid")).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language(usize);

impl Language {
    /// Picks by a code such as `de-AT`; English if there is no such language.
    pub fn find(code: &str) -> Self {
        let code = code.split(['-', '_', '.']).next().unwrap_or_default();
        Self(LANGUAGES.iter().position(|(name, _)| *name == code).unwrap_or(0))
    }

    pub fn code(self) -> &'static str {
        LANGUAGES[self.0].0
    }

    pub fn codes() -> impl Iterator<Item = &'static str> {
        LANGUAGES.iter().map(|(code, _)| *code)
    }

    pub fn next(self) -> Self {
        Self((self.0 + 1) % LANGUAGES.len())
    }

    /// A number with the word for one or for several.
    pub fn count(self, key: &str, number: usize) -> SharedString {
        let word = if number == 1 { self.get(&format!("{key}_one")) } else { self.get(key) };
        format!("{number} {word}").into()
    }

    pub fn get(self, key: &str) -> SharedString {
        all()[self.0].get(key).or_else(|| all()[0].get(key)).cloned().unwrap_or_else(|| key.to_owned().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_every_text() {
        let keys = |texts: &Texts| texts.keys().cloned().collect::<std::collections::BTreeSet<_>>();
        for (texts, (name, _)) in all().iter().zip(LANGUAGES) {
            assert_eq!(keys(texts), keys(&all()[0]), "{name}");
        }
    }

    #[test]
    fn languages_are_found_by_their_code() {
        assert_eq!(Language::find("de-AT").code(), "de");
        assert_eq!(Language::find("xx").code(), "en");
    }
}
