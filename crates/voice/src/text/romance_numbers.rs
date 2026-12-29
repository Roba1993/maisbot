//! Writes numbers as French and Italian words.

/// A language with its own rules here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Romance {
    French,
    Italian,
}

/// The French numbers up to sixteen.
const FR_SMALL: [&str; 17] = [
    "zéro", "un", "deux", "trois", "quatre", "cinq", "six", "sept", "huit", "neuf", "dix", "onze", "douze", "treize", "quatorze",
    "quinze", "seize",
];
/// The French tens from twenty to sixty.
const FR_TENS: [&str; 5] = ["vingt", "trente", "quarante", "cinquante", "soixante"];
/// The Italian numbers up to nineteen.
const IT_SMALL: [&str; 20] = [
    "zero",
    "uno",
    "due",
    "tre",
    "quattro",
    "cinque",
    "sei",
    "sette",
    "otto",
    "nove",
    "dieci",
    "undici",
    "dodici",
    "tredici",
    "quattordici",
    "quindici",
    "sedici",
    "diciassette",
    "diciotto",
    "diciannove",
];
/// The Italian tens from twenty.
const IT_TENS: [&str; 8] = ["venti", "trenta", "quaranta", "cinquanta", "sessanta", "settanta", "ottanta", "novanta"];
/// The Italian ordinals from first to tenth, without their last letter.
const IT_ORDINALS: [&str; 10] = ["prim", "second", "terz", "quart", "quint", "sest", "settim", "ottav", "non", "decim"];

/// French below one hundred.
fn french_tens(n: usize) -> String {
    match n {
        0..=16 => FR_SMALL[n].into(),
        17..=19 => format!("dix-{}", FR_SMALL[n - 10]),
        71 => "soixante et onze".into(),
        80 => "quatre-vingts".into(),
        81..=99 => format!("quatre-vingt-{}", french_tens(n - 80)),
        70..=79 => format!("soixante-{}", french_tens(n - 60)),
        _ => {
            let tens = FR_TENS[n / 10 - 2];
            match n % 10 {
                0 => tens.into(),
                1 => format!("{tens} et un"),
                one => format!("{tens}-{}", FR_SMALL[one]),
            }
        }
    }
}

/// French below one thousand. `last` tells whether nothing follows, only then "cent" and "vingt"
/// take their plural.
fn french_hundreds(n: usize, last: bool) -> String {
    let (hundreds, rest) = (n / 100, n % 100);
    let mut tens = french_tens(rest);
    if rest == 80 && !last {
        tens.pop();
    }
    match (hundreds, rest) {
        (0, _) => tens,
        (1, 0) => "cent".into(),
        (1, _) => format!("cent {tens}"),
        (_, 0) => format!("{} cent{}", FR_SMALL[hundreds], if last { "s" } else { "" }),
        _ => format!("{} cent {tens}", FR_SMALL[hundreds]),
    }
}

/// Italian below one thousand.
///
/// The spaces are not correct spelling, but sound the same and keep the words short.
fn italian_hundreds(n: usize) -> String {
    let (hundreds, rest) = (n / 100, n % 100);
    let front = match hundreds {
        0 => String::new(),
        1 => "cento".into(),
        _ => format!("{}cento", IT_SMALL[hundreds]),
    };
    let tens = match rest {
        0 if hundreds > 0 => String::new(),
        0..=19 => IT_SMALL[rest].into(),
        _ => {
            let (tens, one) = (IT_TENS[rest / 10 - 2], rest % 10);
            match one {
                0 => tens.into(),
                // ventuno, ventotto
                1 | 8 => format!("{}{}", &tens[..tens.len() - 1], IT_SMALL[one]),
                3 => format!("{tens}tré"),
                _ => format!("{tens}{}", IT_SMALL[one]),
            }
        }
    };
    format!("{front} {tens}").trim().to_owned()
}

/// A number in words, below one billion. Larger ones are read digit by digit.
pub(super) fn words(n: u64, lang: Romance) -> String {
    let Ok(n) = usize::try_from(n) else {
        return digits(&n.to_string(), lang);
    };
    let (millions, thousands, rest) = (n / 1_000_000, n / 1000 % 1000, n % 1000);
    if millions > 999 {
        return digits(&n.to_string(), lang);
    }
    let mut parts = Vec::new();
    match lang {
        Romance::French => {
            match millions {
                0 => {}
                1 => parts.push("un million".into()),
                _ => parts.push(format!("{} millions", french_hundreds(millions, true))),
            }
            match thousands {
                0 => {}
                1 => parts.push("mille".into()),
                _ => parts.push(format!("{} mille", french_hundreds(thousands, false))),
            }
            if rest > 0 || parts.is_empty() {
                parts.push(french_hundreds(rest, true));
            }
        }
        Romance::Italian => {
            match millions {
                0 => {}
                1 => parts.push("un milione".into()),
                _ => parts.push(format!("{} milioni", italian_hundreds(millions))),
            }
            match thousands {
                0 => {}
                1 => parts.push("mille".into()),
                // ventitremila
                _ => {
                    let count = italian_hundreds(thousands).replace("tré", "tre");
                    parts.push(format!("{count}mila"));
                }
            }
            if rest > 0 || n == 0 {
                parts.push(italian_hundreds(rest));
            }
        }
    }
    parts.join(" ")
}

/// Digits one by one.
pub(super) fn digits(text: &str, lang: Romance) -> String {
    let names: &[&str] = match lang {
        Romance::French => &FR_SMALL,
        Romance::Italian => &IT_SMALL,
    };
    let all: Vec<_> = text.chars().filter_map(|digit| digit.to_digit(10)).map(|digit| names[digit as usize]).collect();
    all.join(" ")
}

/// Third, or its female form.
pub(super) fn ordinal(n: u64, female: bool, lang: Romance) -> String {
    match (lang, n) {
        (Romance::French, 1) => if female { "première" } else { "premier" }.into(),
        (Romance::French, _) => {
            let word = words(n, lang);
            let stem = match word.strip_suffix("neuf") {
                Some(front) => format!("{front}neuv"),
                None if word.ends_with("cinq") => format!("{word}u"),
                None => word.trim_end_matches('s').trim_end_matches('e').into(),
            };
            // "trois" and "six" keep their s and x, only a plural loses its s.
            if word.ends_with("trois") {
                return format!("{word}ième");
            }
            format!("{stem}ième")
        }
        (Romance::Italian, _) => {
            let end = if female { "a" } else { "o" };
            if let Some(stem) = (n as usize).checked_sub(1).and_then(|index| IT_ORDINALS.get(index)) {
                return format!("{stem}{end}");
            }
            let word = words(n, lang);
            let stem = match word.strip_suffix("tré") {
                Some(front) => format!("{front}tre"),
                None if word.ends_with("sei") => word,
                None => {
                    let mut word = word;
                    word.pop();
                    word
                }
            };
            format!("{stem}esim{end}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_become_words() {
        let cases = [
            (0, "zéro", "zero"),
            (1, "un", "uno"),
            (17, "dix-sept", "diciassette"),
            (21, "vingt et un", "ventuno"),
            (28, "vingt-huit", "ventotto"),
            (33, "trente-trois", "trentatré"),
            (71, "soixante et onze", "settantuno"),
            (77, "soixante-dix-sept", "settantasette"),
            (80, "quatre-vingts", "ottanta"),
            (81, "quatre-vingt-un", "ottantuno"),
            (99, "quatre-vingt-dix-neuf", "novantanove"),
            (100, "cent", "cento"),
            (101, "cent un", "cento uno"),
            (200, "deux cents", "duecento"),
            (280, "deux cent quatre-vingts", "duecento ottanta"),
            (1000, "mille", "mille"),
            (1249, "mille deux cent quarante-neuf", "mille duecento quarantanove"),
            (2026, "deux mille vingt-six", "duemila ventisei"),
            (4711, "quatre mille sept cent onze", "quattromila settecento undici"),
            (23_000, "vingt-trois mille", "ventitremila"),
            (80_000, "quatre-vingt mille", "ottantamila"),
            (200_000, "deux cent mille", "duecentomila"),
            (1_000_000, "un million", "un milione"),
            (2_000_300, "deux millions trois cents", "due milioni trecento"),
        ];
        for (n, french, italian) in cases {
            assert_eq!(words(n, Romance::French), french);
            assert_eq!(words(n, Romance::Italian), italian);
        }
        assert_eq!(words(1_234_567_890, Romance::French).split(' ').count(), 10);
    }

    #[test]
    fn ordinals_have_the_right_ending() {
        let cases = [
            (1, "premier", "primo"),
            (2, "deuxième", "secondo"),
            (3, "troisième", "terzo"),
            (4, "quatrième", "quarto"),
            (5, "cinquième", "quinto"),
            (6, "sixième", "sesto"),
            (9, "neuvième", "nono"),
            (11, "onzième", "undicesimo"),
            (21, "vingt et unième", "ventunesimo"),
            (23, "vingt-troisième", "ventitreesimo"),
            (26, "vingt-sixième", "ventiseiesimo"),
            (80, "quatre-vingtième", "ottantesimo"),
        ];
        for (n, french, italian) in cases {
            assert_eq!(ordinal(n, false, Romance::French), french);
            assert_eq!(ordinal(n, false, Romance::Italian), italian);
        }
        assert_eq!(ordinal(1, true, Romance::French), "première");
        assert_eq!(ordinal(3, true, Romance::Italian), "terza");
    }
}
