//! German number words.

/// Zero to nineteen.
const ONES: [&str; 20] = [
    "null",
    "eins",
    "zwei",
    "drei",
    "vier",
    "fünf",
    "sechs",
    "sieben",
    "acht",
    "neun",
    "zehn",
    "elf",
    "zwölf",
    "dreizehn",
    "vierzehn",
    "fünfzehn",
    "sechzehn",
    "siebzehn",
    "achtzehn",
    "neunzehn",
];
/// The tens, starting at twenty.
const TENS: [&str; 8] = ["zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig"];

/// A number below a thousand billion as words. `one` is the form of a final one: eins, ein or eine.
pub(super) fn words(n: u64, one: &str) -> String {
    for (size, name, many) in [(1_000_000_000, "Milliarde", "Milliarden"), (1_000_000, "Million", "Millionen")] {
        if n >= size {
            let (count, rest) = (n / size, n % size);
            let name = if count == 1 { name } else { many };
            let mut out = format!("{} {name}", words(count, "eine"));
            if rest > 0 {
                out.push(' ');
                out.push_str(&words(rest, one));
            }
            return out;
        }
    }
    let rest = |n: u64| if n == 0 { String::new() } else { words(n, one) };
    match n {
        1000.. => words(n / 1000, "ein") + "tausend" + &rest(n % 1000),
        100.. => words(n / 100, "ein") + "hundert" + &rest(n % 100),
        20.. => {
            let ten = TENS[(n / 10 - 2) as usize];
            match n % 10 {
                0 => ten.to_owned(),
                1 => format!("einund{ten}"),
                digit => format!("{}und{ten}", ONES[digit as usize]),
            }
        }
        1 => one.to_owned(),
        _ => ONES[n as usize].to_owned(),
    }
}

/// Reads the digits one by one.
pub(super) fn digits(text: &str) -> String {
    let words: Vec<_> = text.chars().filter_map(|c| c.to_digit(10)).map(|digit| ONES[digit as usize]).collect();
    words.join(" ")
}

/// A year, "neunzehnhundertneunundneunzig" for 1999.
pub(super) fn year(n: u64) -> String {
    if !(1100..2000).contains(&n) {
        return words(n, "eins");
    }
    let rest = if n.is_multiple_of(100) { String::new() } else { words(n % 100, "eins") };
    words(n / 100, "eins") + "hundert" + &rest
}

/// The stem of an ordinal number, without its ending: "dritt", "zwanzigst".
pub(super) fn ordinal(n: u64) -> String {
    match n {
        1 => "erst".to_owned(),
        3 => "dritt".to_owned(),
        7 => "siebt".to_owned(),
        8 => "acht".to_owned(),
        _ => words(n, "eins") + if n < 20 { "t" } else { "st" },
    }
}

/// The ending of an ordinal number after the given word: "der vierzehnte", "am vierzehnten",
/// otherwise "vierzehnter".
pub(super) fn ending(before: &str) -> &'static str {
    match before.to_lowercase().as_str() {
        "der" | "die" | "das" => "e",
        "am" | "vom" | "zum" | "beim" | "dem" | "den" | "des" | "bis" | "ab" | "seit" | "und" | "oder" | "einem" | "einen"
        | "jeden" => "en",
        _ => "er",
    }
}

/// An integer with or without thousands separators. Long numbers and those with a leading zero
/// are identifiers and read digit by digit.
pub(super) fn integer(text: &str, one: &str) -> String {
    let plain = text.replace('.', "");
    let identifier = (text == plain && plain.len() > 6) || (plain.starts_with('0') && plain.len() > 1) || plain.len() > 12;
    match plain.parse() {
        Ok(n) if !identifier => words(n, one),
        _ => digits(&plain),
    }
}
