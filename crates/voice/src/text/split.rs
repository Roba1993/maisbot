//! Splits a text by language, so that each part is read by the matching model.
//!
//! Every sentence is taken as German, French or Italian first, called its main language. Then
//! English is looked for in it. Single technical terms stay in the main language, for German
//! `loanwords` takes care of their pronunciation.

use std::collections::HashSet;
use std::sync::LazyLock;

use super::patterns::{matches, regex};
use super::words;
use crate::Lang;

static EN: LazyLock<HashSet<&str>> = LazyLock::new(|| words::EN.split(' ').collect());
static BOTH: LazyLock<HashSet<&str>> = LazyLock::new(|| words::BOTH.split(' ').collect());
static DE: LazyLock<HashSet<&str>> = LazyLock::new(|| words::DE.split(' ').collect());
static FR: LazyLock<HashSet<&str>> = LazyLock::new(|| words::FR.split(' ').collect());
static IT: LazyLock<HashSet<&str>> = LazyLock::new(|| words::IT.split(' ').collect());
static SHARED: LazyLock<HashSet<&str>> = LazyLock::new(|| words::SHARED.split(' ').collect());

regex!(WORD, r"\p{L}[\p{L}'’]*");
regex!(AFTER_DIGIT, r"[0-9]\s?\z");
regex!(DE_FORM, r"(?i)[äöüß]|(ung|ungen|keit|heit|lich|liche|lichen|ieren|iert|schaft|chen|isch|ische|ischen)\z");
// Accents at the end say little: "Café" is German, too.
regex!(FR_FORM, r"[çœêîûë]|[éè]\p{L}|\A(j|n|qu|jusqu|lorsqu|puisqu|aujourd)'\p{L}");
regex!(IT_FORM, r"[ìò]|(zione|zioni|ità)\z|\A(un|dell|all|nell|sull|dall|quell|quest|cos|dov|com)'\p{L}");
// "réservation" is French, so this ending says nothing about English there.
regex!(TION, r"tions?\z");
regex!(EN_FORM, r"(n't|'(re|ll|ve|m))\z|\A\p{L}{3,}(ing|tion|tions|ness|ght|ould|ally|edly)\z");
regex!(
    NOT_EN_FORM,
    r"\A(gering|frühling|hering|ring|ding|dring|schmetterling|lehrling|säugling|zwilling|training|meeting|marketing|controlling|recycling|leasing|monitoring|funktion|option|station|nation|aktion|version|position|region|union|million|mission|kommunikation|information|dokumentation|organisation|integration|kombination|situation|konfiguration|installation|navigation|operation|generation|animation|reaktion|produktion|transaktion|redaktion|section)\z"
);
// A unit ends at the end of a sentence, line, quotation or bracket, at a colon or a semicolon.
regex!(UNIT, "[^\\n.!?:;\"“”„«»()]*(?:[.!?:;](?=\\S)[^\\n.!?:;\"“”„«»()]*)*(?:[.!?:;]+\\s*|[\"“”„«»()]\\s*|\\n+|\\z)");
regex!(SPEAKABLE, r"[\p{L}0-9]");

/// A part of the text in one language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The language of the part.
    pub lang: Lang,
    /// The text of the part, without surrounding white space.
    pub text: String,
}

/// What a word says about the language.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Main,
    Unclear,
    English,
}

/// A word and its place in the unit.
struct Word {
    from: usize,
    to: usize,
    kind: Kind,
    both: bool,
}

/// The form of a word that is looked up.
fn normal(word: &str) -> String {
    word.to_lowercase().replace('’', "'")
}

/// Whether a word belongs to a main language.
fn belongs(word: &str, main: Lang) -> bool {
    match main {
        Lang::De => DE.contains(word) || matches(&DE_FORM, word),
        Lang::Fr => FR.contains(word) || matches(&FR_FORM, word),
        Lang::It => IT.contains(word) || matches(&IT_FORM, word),
        Lang::En => false,
    }
}

/// The main language most words of a text speak for, `home` if none is ahead.
///
/// Only words that belong to a single language count.
fn main_language(text: &str, home: Lang) -> Lang {
    let mut votes = [(Lang::De, 0), (Lang::Fr, 0), (Lang::It, 0)];
    for found in WORD.find_iter(text).flatten() {
        let word = normal(found.as_str());
        let word = word.as_str();
        if SHARED.contains(word) || EN.contains(word) || BOTH.contains(word) {
            continue;
        }
        let mut fits = votes.iter_mut().filter(|(lang, _)| belongs(word, *lang));
        if let (Some((_, count)), None) = (fits.next(), fits.next()) {
            *count += 1;
        }
    }
    let most = votes.iter().map(|(_, count)| *count).max().unwrap_or(0);
    let mut ahead = votes.iter().filter(|(_, count)| *count == most);
    match (ahead.next(), ahead.next()) {
        (Some((lang, _)), None) => *lang,
        _ => home,
    }
}

/// Judges a word in a sentence of the language `main`. `before` is the text in front of it.
fn kind(word: &str, before: &str, main: Lang) -> Kind {
    let word = normal(word);
    let word = word.as_str();
    // 9:30 am
    if matches!(word, "am" | "pm") && matches(&AFTER_DIGIT, before) {
        return Kind::English;
    }
    if belongs(word, main) {
        return Kind::Main;
    }
    if BOTH.contains(word) {
        return Kind::Unclear;
    }
    let form = matches(&EN_FORM, word) && !matches(&NOT_EN_FORM, word) && (main == Lang::De || !matches(&TION, word));
    let english = EN.contains(word) || form;
    if english { Kind::English } else { Kind::Unclear }
}

/// All words of a text in the language `main`.
fn words_of(text: &str, main: Lang) -> Vec<Word> {
    WORD.find_iter(text)
        .flatten()
        .map(|found| Word {
            from: found.start(),
            to: found.end(),
            kind: kind(found.as_str(), &text[..found.start()], main),
            both: BOTH.contains(found.as_str().to_lowercase().as_str()),
        })
        .collect()
}

/// Collects parts and joins neighbours of the same language.
#[derive(Default)]
struct Parts(Vec<(Option<Lang>, String)>);

impl Parts {
    /// Appends text. Text without a known language joins whatever stands before it.
    fn add(&mut self, lang: Option<Lang>, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.0.last_mut() {
            Some((last, all)) if last.is_none() || lang.is_none() || *last == lang => {
                *last = last.or(lang);
                all.push_str(text);
            }
            _ => self.0.push((lang, text.to_owned())),
        }
    }
}

/// Splits a text by language: per sentence or quotation, and English runs inside sentences.
///
/// `home` is the user's language. It decides where the words do not.
pub fn split_languages(text: &str, home: Lang) -> Vec<Part> {
    let count = |words: &[Word], kind| words.iter().filter(|word| word.kind == kind).count();
    let native = match home {
        Lang::En => Lang::De,
        other => other,
    };
    let native = main_language(text, native);
    // For sentences without a single clear word.
    let all = words_of(text, native);
    let (english, other) = (count(&all, Kind::English), count(&all, Kind::Main));
    let base = if english > other || (english == other && home == Lang::En) { Lang::En } else { native };

    let mut parts = Parts::default();
    for unit in UNIT.find_iter(text).flatten() {
        let unit = unit.as_str();
        let main = main_language(unit, native);
        let words = words_of(unit, main);
        let (english, other) = (count(&words, Kind::English), count(&words, Kind::Main));
        // The name of a table row or list entry, like "Right:", is no reason to change the voice.
        let label = words.len() == 1 && unit.trim_end().ends_with(':');
        if words.is_empty() || (label && other == 0) {
            parts.add(None, unit);
        } else if english == 0 {
            let lang = match (other, words.len()) {
                (0, 1) => None,
                (0, _) => Some(base),
                _ => Some(main),
            };
            parts.add(lang, unit);
        } else if (other == 0 && words.len() > 1) || (english > 2 * other && other < 3) {
            parts.add(Some(Lang::En), unit);
        } else {
            split_unit(unit, main, &words, &mut parts);
        }
    }

    parts
        .0
        .into_iter()
        .map(|(lang, text)| Part { lang: lang.unwrap_or(base), text: text.trim().to_owned() })
        .filter(|part| matches(&SPEAKABLE, &part.text))
        .collect()
}

/// Cuts English runs out of a sentence in the language `main`.
///
/// A run contains no word of that language. It needs three words, two of them clearly English, or is a pair
/// like "Access denied".
fn split_unit(unit: &str, main: Lang, words: &[Word], parts: &mut Parts) {
    let mut at = 0;
    let mut i = 0;
    while i < words.len() {
        if words[i].kind != Kind::English {
            i += 1;
            continue;
        }
        let (mut end, mut last, mut sure) = (i, i, 1);
        while end + 1 < words.len() && words[end + 1].kind != Kind::Main {
            end += 1;
            if words[end].kind == Kind::English {
                last = end;
                sure += 1;
            }
        }
        let mut first = i;
        while first > 0 && words[first - 1].both && words[first - 1].from >= at {
            first -= 1;
        }
        if (last - first >= 2 && sure >= 2) || (first < i && last == i) {
            parts.add(Some(main), &unit[at..words[first].from]);
            at = words.get(last + 1).map_or(unit.len(), |word| word.from);
            debug_assert!(at >= words[last].to);
            parts.add(Some(Lang::En), &unit[words[first].from..at]);
        }
        i = end + 1;
    }
    parts.add(Some(main), &unit[at..]);
}
