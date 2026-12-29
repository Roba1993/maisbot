//! Writes numbers, dates, times, amounts and abbreviations as German words.
//!
//! Speech models read digits unreliably, amounts even wrongly.

use fancy_regex::Captures;
use unicode_normalization::UnicodeNormalization;

use super::numbers::{digits, ending, integer, ordinal, words, year};
use super::patterns::{group, regex, replace};

/// The months in order.
const MONTHS: [&str; 12] =
    ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"];

/// The months as pattern.
macro_rules! month {
    () => {
        "Januar|Februar|März|April|Mai|Juni|Juli|August|September|Oktober|November|Dezember"
    };
}
/// 1.249 or 1249 as pattern.
macro_rules! number {
    () => {
        r"[0-9]{1,3}(?:\.[0-9]{3})+|[0-9]+"
    };
}
/// The start of an abbreviation: no letter, digit or underscore before it.
macro_rules! start {
    () => {
        "(?<![0-9A-Za-z_])"
    };
}

regex!(FOR_EXAMPLE, concat!(start!(), r"z\.\s?B\."));
regex!(THAT_IS, concat!(start!(), r"d\.\s?h\."));
regex!(AMONG_OTHERS, concat!(start!(), r"u\.\s?a\."));
regex!(SHORT, concat!(start!(), r"(bzw|ca|inkl|ggf|Nr|Str|Dr)\."));
regex!(AND_SO_ON_END, concat!(start!(), r"(usw|etc)\.(?=\s+\p{Lu}|\s*\z)"));
regex!(USW, concat!(start!(), r"usw\."));
regex!(ETC, concat!(start!(), r"etc\."));
regex!(AND, r"\s&\s");
regex!(DATE, r"(?:(\p{L}+)(\s+))?(?<![0-9.,])([0-9]{1,2})\.\s?([0-9]{1,2})\.([0-9]{4}|[0-9]{2}(?![0-9]))?(?![0-9])");
regex!(DATE_WITH_MONTH, concat!(r"(?:(\p{L}+)(\s+))?(?<![0-9.,])([0-9]{1,2})\.\s+(", month!(), r")(?:\s+([0-9]{4}))?(?!\p{L})"));
regex!(ORDINAL, r"(?i)(?<!\p{L})(der|die|das|dem|den|des|am|vom|zum|beim|ab|bis|und|oder)(\s+)([0-9]{1,3})\.(?=\s+\p{L})");
regex!(YEAR, concat!("(", month!(), r"|Jahr|Jahre|Jahres)\s+([0-9]{4})(?![0-9])"));
regex!(TIME, r"(?<![0-9:])([01]?[0-9]|2[0-4]):([0-5][0-9])(?![0-9:])(\s*Uhr)?");
regex!(HOUR, r"(?<![0-9.,])([0-9]{1,2})\s+Uhr");
regex!(EURO_FIRST, concat!(r"€\s?(", number!(), r")(,[0-9]{2})?(?![0-9,])"));
regex!(EURO, concat!("(?<![0-9.,])(", number!(), r")(?:,([0-9]{2}|-+|–))?\s*(?:€|(?:EUR|Euro)(?![0-9A-Za-z_]))"));
regex!(DECIMAL, concat!("(?<![0-9.,])(", number!(), "),([0-9]+)"));
regex!(DOTTED, r"(?<![0-9.])[0-9]+(?:\.[0-9]+)+(?![0-9.]*[0-9])");
regex!(THOUSANDS, r"\A[0-9]{1,3}(\.[0-9]{3})+\z");
regex!(MINUS, r"(\A|\s)[-−](?=[0-9])");
regex!(GLUED, r"(\p{L})(?=[0-9])|([0-9])(?=\p{L})");
regex!(DIGITS, "[0-9]+");
regex!(PERCENT, r"\s*%");

/// A group as number. The patterns only allow a few digits, so this cannot overflow.
fn value(found: &Captures, index: usize) -> u64 {
    group(found, index).parse().unwrap_or(0)
}

/// A space and the year, or nothing if the date has none.
fn year_after(text: &str) -> String {
    match text.parse() {
        Ok(n) if text.len() == 2 => format!(" {}", year(2000 + n)),
        Ok(n) => format!(" {}", year(n)),
        Err(_) => String::new(),
    }
}

/// Writes a German text the way it is spoken.
pub fn spoken(text: &str) -> String {
    let mut t: String = text.nfc().collect();
    let mut step = |regex: &fancy_regex::Regex, with: &dyn Fn(&Captures) -> String| {
        t = replace(&t, regex, with);
    };

    step(&FOR_EXAMPLE, &|_| "zum Beispiel".into());
    step(&THAT_IS, &|_| "das heißt".into());
    step(&AMONG_OTHERS, &|_| "unter anderem".into());
    step(&SHORT, &|m| {
        match group(m, 1) {
            "bzw" => "beziehungsweise",
            "ca" => "circa",
            "inkl" => "inklusive",
            "ggf" => "gegebenenfalls",
            "Nr" => "Nummer",
            "Str" => "Straße",
            _ => "Doktor",
        }
        .into()
    });
    // At the end of a sentence the full stop stays.
    step(&AND_SO_ON_END, &|m| {
        match group(m, 1) {
            "usw" => "und so weiter.",
            _ => "et cetera.",
        }
        .into()
    });
    step(&USW, &|_| "und so weiter".into());
    step(&ETC, &|_| "et cetera".into());
    step(&AND, &|_| " und ".into());

    // 03.12.2026, 3.12.
    step(&DATE, &|m| {
        let (day, month) = (value(m, 3), value(m, 4));
        if !(1..=31).contains(&day) || !(1..=12).contains(&month) {
            return group(m, 0).into();
        }
        let before = group(m, 1);
        format!(
            "{before}{}{}{} {}{}",
            group(m, 2),
            ordinal(day),
            ending(before),
            MONTHS[month as usize - 1],
            year_after(group(m, 5))
        )
    });
    // 14. März 2026
    step(&DATE_WITH_MONTH, &|m| {
        let before = group(m, 1);
        format!("{before}{}{}{} {}{}", group(m, 2), ordinal(value(m, 3)), ending(before), group(m, 4), year_after(group(m, 5)))
    });
    // der 2. Auftrag, am 30. und 31.
    step(&ORDINAL, &|m| {
        let before = group(m, 1);
        format!("{before}{}{}{}", group(m, 2), ordinal(value(m, 3)), ending(before))
    });
    step(&YEAR, &|m| format!("{} {}", group(m, 1), year(value(m, 2))));
    // 9:30 Uhr
    step(&TIME, &|m| {
        let minutes = match value(m, 2) {
            0 => String::new(),
            n => format!(" {}", words(n, "eins")),
        };
        format!("{} Uhr{minutes}", words(value(m, 1), "ein"))
    });
    step(&HOUR, &|m| format!("{} Uhr", words(value(m, 1), "ein")));
    // 1.249,50 Euro
    step(&EURO_FIRST, &|m| format!("{}{} Euro", group(m, 1), group(m, 2)));
    step(&EURO, &|m| {
        let cents = match value(m, 2) {
            0 => String::new(),
            n => format!(" und {} Cent", words(n, "ein")),
        };
        format!("{} Euro{cents}", integer(group(m, 1), "ein"))
    });
    // 3,5 and 2.0 and 192.168.1.1
    step(&DECIMAL, &|m| format!("{} Komma {}", integer(group(m, 1), "eins"), digits(group(m, 2))));
    step(&DOTTED, &|m| {
        let all = group(m, 0);
        if super::patterns::matches(&THOUSANDS, all) {
            return integer(all, "eins");
        }
        let parts: Vec<_> = all.split('.').map(|part| integer(part, "eins")).collect();
        parts.join(" Punkt ")
    });
    step(&MINUS, &|m| format!("{}minus ", group(m, 1)));
    step(&GLUED, &|m| format!("{}{} ", group(m, 1), group(m, 2)));
    step(&DIGITS, &|m| integer(group(m, 0), "eins"));
    step(&PERCENT, &|_| " Prozent".into());
    t
}
