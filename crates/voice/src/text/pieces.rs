//! The complete way from an answer to speakable pieces.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use super::loanwords::loanwords;
use super::patterns::{group, regex, replace};
use super::romance_numbers::Romance;
use super::{plain, romance, split_languages, spoken};
use crate::Lang;

regex!(QUOTES, "[\"“”„«»()\\[\\]]");
regex!(BRACKET_OPEN, r"(?:\A|\s+)[(\[]\s*");
regex!(BRACKET_CLOSE, r"\s*[)\]](?=\s|\z)");
regex!(COMMAS, r"(?:([.!?:])\s+)?\s*,(?:\s*,)*(?:\s*([.!?:]))?");
regex!(UUID, r"(?i)(?<!\p{L})uuid(?!\p{L})");
regex!(APOSTROPHES, "[’‘]");
regex!(DASHES, r"\s*[–—]\s*");
regex!(COLONS, r"\s*:(?=\s|\z)");
regex!(SPACES, r"\s+");

/// A part of the answer that one model reads in one go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    /// The language, which decides on the model.
    pub lang: Lang,
    /// The text, written the way it is spoken.
    pub say: String,
}

/// Replaces characters the model does not know, as Kyutai's configuration asks for.
fn clean(text: &str) -> String {
    let t: String = text.nfc().collect();
    // Brackets are heard as a short pause.
    let t = replace(&t, &BRACKET_OPEN, |_| " , ".into());
    let t = replace(&t, &BRACKET_CLOSE, |_| ",".into());
    let t = replace(&t, &UUID, |_| "U U I D".into());
    let t = replace(&t, &QUOTES, |_| String::new());
    let t = replace(&t, &APOSTROPHES, |_| "'".into());
    let t = replace(&t, &DASHES, |_| ", ".into());
    let t = t.replace(';', ",");
    // Only the strongest of several marks in a row counts.
    let t = replace(&t, &COMMAS, |m| match (group(m, 1), group(m, 2)) {
        ("", "") => ",".into(),
        ("", mark) | (mark, _) => mark.into(),
    });
    let t = t.trim_start_matches([',', ' ']);
    replace(t, &SPACES, |_| " ".into()).trim().to_owned()
}

/// Splits a Markdown answer into speakable pieces, one language each.
///
/// `home` is the user's language. It decides where the words do not.
pub fn pieces(markdown: &str, home: Lang) -> Vec<Piece> {
    split_languages(&plain(markdown), home)
        .into_iter()
        .map(|part| {
            let mut say = match part.lang {
                Lang::De => clean(&loanwords(&spoken(&part.text))),
                // `ptts` writes English numbers out.
                Lang::En => clean(&part.text),
                Lang::It => clean(&romance::spoken(&part.text, Romance::Italian)),
                // The French model never saw a colon.
                Lang::Fr => {
                    let text = romance::spoken(&part.text, Romance::French);
                    clean(&replace(&text, &COLONS, |_| ",".into()))
                }
            };
            // Without punctuation the model tends to cut off the last word.
            if !say.ends_with(['.', '!', '?', ',', ':']) {
                say.push(',');
            }
            Piece { lang: part.lang, say }
        })
        .collect()
}
