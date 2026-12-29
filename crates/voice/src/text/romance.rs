//! Writes numbers, dates, times, amounts and abbreviations as French or Italian words.
//!
//! `ptts` has rules for both languages, but leaves dates, times and percentages as digits and
//! reads some numbers wrongly. Mail and web addresses are left to it.

use fancy_regex::{Captures, Regex};
use unicode_normalization::UnicodeNormalization;

use super::patterns::{group, regex, replace};
use super::romance_numbers::{Romance, digits, ordinal, words};

/// The French months in order.
const FR_MONTHS: [&str; 12] =
    ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"];
/// The Italian months in order.
const IT_MONTHS: [&str; 12] = [
    "gennaio",
    "febbraio",
    "marzo",
    "aprile",
    "maggio",
    "giugno",
    "luglio",
    "agosto",
    "settembre",
    "ottobre",
    "novembre",
    "dicembre",
];

/// A whole number with groups of three, as pattern.
macro_rules! number {
    () => {
        r"[0-9]{1,3}(?:[.'’][0-9]{3})+(?![0-9])|[0-9]+"
    };
}
/// No digit, letter or part of an address before a number.
macro_rules! start {
    () => {
        r"(?<![\p{L}0-9@_/.,=-])"
    };
}
/// No letter after a word.
macro_rules! end {
    () => {
        r"(?![\p{L}0-9])"
    };
}

regex!(NARROW, r"[\x{00A0}\x{202F}\x{2009}]");
regex!(FR_SPACED, r"(?<![0-9] |[0-9.,])([1-9][0-9]{0,2})((?: [0-9]{3})+)(?![0-9]| [0-9])");
regex!(FR_MISTER, r"(?<!\p{L})M\.(?=\s+\p{Lu})");
regex!(FR_MADAM, r"(?<!\p{L})Mme(?!\p{L})\.?");
regex!(FR_MISS, r"(?<!\p{L})Mlle(?!\p{L})\.?");
regex!(FR_EXAMPLE, r"(?<!\p{L})p\.\s?ex\.");
regex!(FR_THAT_IS, r"(?<!\p{L})c\.?-à-d\.");
regex!(FR_ABOUT, r"(?<!\p{L})env\.");
regex!(NUMBER_SIGN, r"(?i)(?<!\p{L})(?:n[°º]|nr\.|n\.(?=\s?[0-9]))\s?");
regex!(ETC_END, r"(?<!\p{L})(?:etc|ecc)\.(?=\s+\p{Lu}|\s*\z)");
regex!(ETC, r"(?<!\p{L})(?:etc|ecc)\.");
regex!(IT_MISTER, r"(?i)(?<!\p{L})sig\.(?!\s?ra)");
regex!(IT_MADAM, r"(?i)(?<!\p{L})sig\.\s?ra(?!\p{L})\.?");
regex!(IT_DOCTOR, r"(?i)(?<!\p{L})dott\.(?!\s?ssa)");
regex!(IT_EXAMPLE, r"(?i)(?<!\p{L})(?:ad|p\.)\s?es\.");
regex!(IT_ABOUT, r"(?<!\p{L})ca\.");
regex!(AND, r"\s&\s");
regex!(PHONE, concat!(start!(), r"(\+[0-9]{1,3}[ .]?[0-9]{1,3}|0[0-9]{1,3})((?:[ ./][0-9]{2,7}){1,5})(?![0-9]|[.,/][0-9])"));
regex!(DATE, concat!(start!(), r"([0-9]{1,2})([./])([0-9]{1,2})\2([0-9]{4}|[0-9]{2})(?![0-9]|[./][0-9])"));
regex!(
    FIRST,
    concat!(
        start!(),
        r"1(?:er|°|º)?(?=\s+(?:janvier|février|mars|avril|mai|juin|juillet|août|septembre|octobre|novembre|décembre|gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|agosto|settembre|ottobre|novembre|dicembre)(?!\p{L}))"
    )
);
regex!(FR_ORDINAL, concat!(start!(), r"([0-9]{1,3})(er|ère|re|ème|e)", end!()));
regex!(IT_ORDINAL, concat!(start!(), r"([0-9]{1,3})([°ºª])(?!\s?C)"));
regex!(
    FR_TIME,
    concat!(start!(), r"([01]?[0-9]|2[0-4])(?:\s?(?:h|heures?)\s?([0-5][0-9])?|:([0-5][0-9])(?:\s?h)?)(?![\p{L}0-9:])")
);
regex!(IT_TIME, concat!(start!(), r"([01]?[0-9]|2[0-4]):([0-5][0-9])(?![\p{L}0-9:])"));
regex!(IT_TIME_DOT, r"(?i)(?<!\p{L})((?:d?alle|ore|le)\s+)([01]?[0-9]|2[0-4])\.([0-5][0-9])(?![\p{L}0-9]|[.,][0-9])");
regex!(IT_ONE, r"(?i)(?<!\p{L})(d?all')1(?![\p{L}0-9]|[.,:][0-9])");
regex!(
    MONEY,
    concat!(
        start!(),
        "(",
        number!(),
        r")(?:[.,]([0-9]{2}|[-–]+))?\s?(€|EUR|[Ee]uros?|CHF|[Ff]rancs?|[Ff]ranchi|[Ff]ranco|\$|USD)",
        end!()
    )
);
regex!(
    MONEY_FIRST,
    concat!(r"(?<![\p{L}0-9])(€|EUR|CHF|\$|USD)\s?(", number!(), r")(?:[.,]([0-9]{2}|[-–]+))?(?![0-9]|[.,][0-9])")
);
regex!(MINUS, r"(\A|\s)[-−](?=[0-9])");
regex!(DECIMAL, concat!(start!(), "(", number!(), r"),([0-9]+)(?![0-9]|[.,][0-9])"));
regex!(DOTTED, concat!(start!(), r"[0-9]+(?:\.[0-9]+)+(?![\p{L}0-9@/]|[.,][0-9])"));
regex!(GROUPED, r"\A[0-9]{1,3}(?:[.'’][0-9]{3})+\z");
regex!(WHOLE, concat!(start!(), "(", number!(), r")(?![0-9@_/]|[.,][0-9])(\s?\p{L})?"));
regex!(PERCENT, r"\s*%");
regex!(CELSIUS, r"\s*°\s?C(?!\p{L})");
regex!(UNIT, r"(?<=\p{L})\s(kg|km)(?!\p{L})");

/// A number written with or without groups.
fn value(text: &str) -> u64 {
    let plain: String = text.chars().filter(char::is_ascii_digit).collect();
    plain.parse().unwrap_or(u64::MAX)
}

/// An amount with its currency. `cents` may be empty or dashes.
fn money(whole: &str, cents: &str, currency: &str, lang: Romance) -> String {
    use Romance::{French, Italian};
    let n = value(whole);
    let one = n == 1;
    let sign = currency.to_lowercase();
    let name = match (lang, sign.as_str()) {
        (French, "$" | "usd") => {
            if n < 2 {
                "dollar"
            } else {
                "dollars"
            }
        }
        (Italian, "$" | "usd") => {
            if one {
                "dollaro"
            } else {
                "dollari"
            }
        }
        (French, s) if s == "chf" || s.starts_with("fran") => {
            if n < 2 {
                "franc"
            } else {
                "francs"
            }
        }
        (Italian, s) if s == "chf" || s.starts_with("fran") => {
            if one {
                "franco"
            } else {
                "franchi"
            }
        }
        (French, _) => {
            if n < 2 {
                "euro"
            } else {
                "euros"
            }
        }
        (Italian, _) => "euro",
    };
    // "un million d'euros", "un milione di euro"
    let link = match lang {
        _ if n == 0 || !n.is_multiple_of(1_000_000) => "",
        French if name.starts_with('e') => "d'",
        French => "de ",
        Italian => "di ",
    };
    let count = if one { "un".into() } else { words(n, lang) };
    let cents = match (cents.parse::<u64>(), lang) {
        (Err(_) | Ok(0), _) => String::new(),
        (Ok(1), French) => " et un centime".into(),
        (Ok(1), Italian) => " e un centesimo".into(),
        (Ok(n), French) => format!(" et {} centimes", words(n, lang)),
        (Ok(n), Italian) => format!(" e {} centesimi", words(n, lang)),
    };
    format!("{count} {link}{name}{cents}")
}

/// A time of day in French.
fn french_time(hour: u64, minutes: &str) -> String {
    let count = words(hour, Romance::French);
    // "une heure", "vingt et une heures"
    let count = match count.strip_suffix("un") {
        Some(front) => format!("{front}une"),
        None => count,
    };
    let name = if hour < 2 { "heure" } else { "heures" };
    match minutes.parse() {
        Err(_) | Ok(0) => format!("{count} {name}"),
        Ok(minutes) => format!("{count} {name} {}", words(minutes, Romance::French)),
    }
}

/// A time of day in Italian.
fn italian_time(hour: u64, minutes: &str) -> String {
    let count = match hour {
        1 => "una".into(),
        _ => words(hour, Romance::Italian),
    };
    match minutes.parse() {
        Err(_) | Ok(0) => count,
        Ok(minutes) => format!("{count} e {}", words(minutes, Romance::Italian)),
    }
}

/// The digits behind the comma: one or two as number, more or with a leading zero one by one.
fn behind_comma(text: &str, lang: Romance) -> String {
    if text.len() > 2 || text.starts_with('0') { digits(text, lang) } else { words(value(text), lang) }
}

/// Writes a French or Italian text the way it is spoken.
pub(super) fn spoken(text: &str, lang: Romance) -> String {
    let french = lang == Romance::French;
    let pick = |fr: &'static str, it: &'static str| if french { fr } else { it };
    let mut t: String = text.nfc().collect();
    let mut step = |regex: &Regex, with: &dyn Fn(&Captures) -> String| {
        t = replace(&t, regex, with);
    };

    step(&NARROW, &|_| " ".into());
    if french {
        step(&FR_MISTER, &|_| "Monsieur".into());
        step(&FR_MADAM, &|_| "Madame".into());
        step(&FR_MISS, &|_| "Mademoiselle".into());
        step(&FR_EXAMPLE, &|_| "par exemple".into());
        step(&FR_THAT_IS, &|_| "c'est-à-dire".into());
        step(&FR_ABOUT, &|_| "environ".into());
    } else {
        step(&IT_MADAM, &|_| "signora".into());
        step(&IT_MISTER, &|_| "signor".into());
        step(&IT_DOCTOR, &|_| "dottor".into());
        step(&IT_EXAMPLE, &|_| "ad esempio".into());
        step(&IT_ABOUT, &|_| "circa".into());
    }
    step(&NUMBER_SIGN, &|_| pick("numéro ", "numero ").into());
    // At the end of a sentence the full stop stays.
    step(&ETC_END, &|_| pick("et cetera.", "eccetera.").into());
    step(&ETC, &|_| pick("et cetera", "eccetera").into());
    step(&AND, &|_| pick(" et ", " e ").into());

    // 03.12.2026, 3/12/26
    step(&DATE, &|m| {
        let (day, month, year) = (value(group(m, 1)), value(group(m, 3)), group(m, 4));
        if !(1..=31).contains(&day) || !(1..=12).contains(&month) {
            return group(m, 0).into();
        }
        let day = match day {
            1 => ordinal(1, false, lang),
            _ => words(day, lang),
        };
        let months = if french { FR_MONTHS } else { IT_MONTHS };
        let century = if year.len() == 2 { 2000 } else { 0 };
        let year = words(century + value(year), lang);
        format!("{day} {} {year}", months[month as usize - 1])
    });
    if french {
        // 25 000, but not "en 2026 100 clients"
        step(&FR_SPACED, &|m| format!("{}{}", group(m, 1), group(m, 2).replace(' ', ".")));
    }
    // 01 23 45 67 89, +39 02 1234567
    step(&PHONE, &|m| {
        let all = group(m, 0);
        let plus = if all.starts_with('+') { pick("plus ", "più ") } else { "" };
        let groups: Vec<_> =
            all.split(|c: char| !c.is_ascii_digit()).filter(|part| !part.is_empty()).map(|part| digits(part, lang)).collect();
        format!("{plus}{}", groups.join(", "))
    });
    step(&FIRST, &|_| ordinal(1, false, lang));
    if french {
        step(&FR_ORDINAL, &|m| {
            let female = matches!(group(m, 2), "re" | "ère");
            ordinal(value(group(m, 1)), female, lang)
        });
        step(&FR_TIME, &|m| {
            let minutes = [group(m, 2), group(m, 3)].concat();
            french_time(value(group(m, 1)), &minutes)
        });
    } else {
        step(&IT_ORDINAL, &|m| ordinal(value(group(m, 1)), group(m, 2) == "ª", lang));
        step(&IT_TIME, &|m| italian_time(value(group(m, 1)), group(m, 2)));
        step(&IT_TIME_DOT, &|m| {
            let time = italian_time(value(group(m, 2)), group(m, 3));
            format!("{}{time}", group(m, 1))
        });
        step(&IT_ONE, &|m| format!("{}una", group(m, 1)));
    }
    step(&MONEY_FIRST, &|m| money(group(m, 2), group(m, 3), group(m, 1), lang));
    step(&MONEY, &|m| money(group(m, 1), group(m, 2), group(m, 3), lang));
    step(&MINUS, &|m| format!("{}{} ", group(m, 1), pick("moins", "meno")));
    // 3,5 and 2.0
    step(&DECIMAL, &|m| {
        let whole = words(value(group(m, 1)), lang);
        let comma = pick("virgule", "virgola");
        format!("{whole} {comma} {}", behind_comma(group(m, 2), lang))
    });
    step(&DOTTED, &|m| {
        let all = group(m, 0);
        if super::patterns::matches(&GROUPED, all) {
            return words(value(all), lang);
        }
        let parts: Vec<_> = all.split('.').map(|part| words(value(part), lang)).collect();
        parts.join(pick(" point ", " punto "))
    });
    step(&WHOLE, &|m| {
        let (number, next) = (group(m, 1), group(m, 2));
        let word = match number {
            // un cliente
            "1" if next.starts_with(' ') => "un".into(),
            _ if number.len() > 1 && number.starts_with('0') => digits(number, lang),
            _ => words(value(number), lang),
        };
        // 4K
        let gap = if next.is_empty() || next.starts_with(' ') { "" } else { " " };
        format!("{word}{gap}{next}")
    });
    step(&PERCENT, &|_| pick(" pour cent", " per cento").into());
    step(&CELSIUS, &|_| pick(" degrés", " gradi").into());
    step(&UNIT, &|m| {
        match group(m, 1) {
            "kg" => pick(" kilos", " chili"),
            _ => pick(" kilomètres", " chilometri"),
        }
        .into()
    });
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compares texts with the way they should be spoken.
    fn check(lang: Romance, cases: &[(&str, &str)]) {
        let wrong: Vec<_> = cases
            .iter()
            .map(|(text, right)| (text, spoken(text, lang), right))
            .filter(|(_, ours, right)| ours != *right)
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn french_is_written_as_spoken() {
        check(
            Romance::French,
            &[
                (
                    "1 249,50 € depuis le 03.12.2026",
                    "mille deux cent quarante-neuf euros et cinquante centimes depuis le trois décembre deux mille vingt-six",
                ),
                (
                    "le 1/3/26 à 9h30, puis à 14:15.",
                    "le premier mars deux mille vingt-six à neuf heures trente, puis à quatorze heures quinze.",
                ),
                ("le 1er mars 2026 à 9 h.", "le premier mars deux mille vingt-six à neuf heures."),
                ("à 21 heures ou à 1 h", "à vingt et une heures ou à une heure"),
                (
                    "M. Dupont et Mme Lefèvre ont 3,5 % de remise.",
                    "Monsieur Dupont et Madame Lefèvre ont trois virgule cinq pour cent de remise.",
                ),
                (
                    "Commande n° 4711, 25 000 pièces, env. 12 kg.",
                    "Commande numéro quatre mille sept cent onze, vingt-cinq mille pièces, environ douze kilos.",
                ),
                ("Appelez le 01 23 45 67 89.", "Appelez le zéro un, deux trois, quatre cinq, six sept, huit neuf."),
                (
                    "Prix : 1.249,50 EUR, p. ex. pour 80 clients.",
                    "Prix : mille deux cent quarante-neuf euros et cinquante centimes, par exemple pour quatre-vingts clients.",
                ),
                ("CHF 1'250.00 et 95 francs", "mille deux cent cinquante francs et quatre-vingt-quinze francs"),
                ("1 000 000 €", "un million d'euros"),
                ("info2@firma.ch ou www.exolynk.com", "info2@firma.ch ou www.exolynk.com"),
                ("Version 2.0, 15 °C, -5 degrés, etc.", "Version deux point zéro, quinze degrés, moins cinq degrés, et cetera."),
                ("la 2e relance et la 1re facture", "la deuxième relance et la première facture"),
                ("Il y a 3 commandes. 2 sont en retard.", "Il y a trois commandes. deux sont en retard."),
                ("0,05 et 12,75", "zéro virgule zéro cinq et douze virgule soixante-quinze"),
            ],
        );
    }

    #[test]
    fn italian_is_written_as_spoken() {
        check(
            Romance::Italian,
            &[
                (
                    "1.249,50 € dal 03.12.2026",
                    "mille duecento quarantanove euro e cinquanta centesimi dal tre dicembre duemila ventisei",
                ),
                (
                    "il 3/12/2026 alle 9:30, poi alle 14.15.",
                    "il tre dicembre duemila ventisei alle nove e trenta, poi alle quattordici e quindici.",
                ),
                ("il 1° marzo 2026 alle ore 9.", "il primo marzo duemila ventisei alle ore nove."),
                ("all'1 o alle 13:00", "all'una o alle tredici"),
                (
                    "Il sig. Rossi e la sig.ra Bianchi hanno il 3,5 % di sconto.",
                    "Il signor Rossi e la signora Bianchi hanno il tre virgola cinque per cento di sconto.",
                ),
                (
                    "Ordine n. 4711, 25.000 pezzi, ca. 12 kg.",
                    "Ordine numero quattromila settecento undici, venticinquemila pezzi, circa dodici chili.",
                ),
                ("Chiami lo 02 1234567.", "Chiami lo zero due, uno due tre quattro cinque sei sette."),
                (
                    "Prezzo: 1.249,50 EUR, ad es. per 80 clienti.",
                    "Prezzo: mille duecento quarantanove euro e cinquanta centesimi, ad esempio per ottanta clienti.",
                ),
                ("CHF 1'250.00 e 95 franchi", "mille duecento cinquanta franchi e novantacinque franchi"),
                ("1 cliente, 1 euro, la 3ª volta", "un cliente, un euro, la terza volta"),
                ("Versione 2.0, 15 °C, -5 gradi, ecc.", "Versione due punto zero, quindici gradi, meno cinque gradi, eccetera."),
            ],
        );
    }
}
