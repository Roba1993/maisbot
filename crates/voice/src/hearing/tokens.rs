//! Turns the numbers the model writes into text.

/// The word pieces of the model.
pub struct Vocabulary(Vec<String>);

/// Text in one language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub text: String,
    /// The language the model noticed, such as `de`. It follows the text, so it is missing at
    /// first.
    pub lang: Option<String>,
}

impl Vocabulary {
    /// Reads the list with one piece per line.
    pub fn new(list: &str) -> Self {
        Self(list.lines().map(str::to_owned).collect())
    }

    /// Joins pieces to text.
    pub fn parts(&self, ids: &[usize]) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        let mut text = String::new();
        for piece in ids.iter().filter_map(|id| self.0.get(*id)) {
            if let Some(lang) = language(piece) {
                let lang = Some(lang.to_owned());
                if !text.trim().is_empty() {
                    let text = text.trim().to_owned();
                    parts.push(Part { text, lang });
                } else if let Some(last) = parts.last_mut() {
                    last.lang = lang;
                }
                text.clear();
            } else if piece != "<unk>" {
                text.push_str(&piece.replace('▁', " "));
            }
        }
        if !text.trim().is_empty() {
            parts.push(Part { text: text.trim().to_owned(), lang: None });
        }
        parts
    }
}

/// The language of a mark such as `<de-DE>`.
fn language(piece: &str) -> Option<&str> {
    let mark = piece.strip_prefix('▁').unwrap_or(piece);
    let (lang, region) = mark.strip_prefix('<')?.strip_suffix('>')?.split_once('-')?;
    let fits = (2..=3).contains(&lang.len())
        && lang.bytes().all(|b| b.is_ascii_lowercase())
        && (2..=4).contains(&region.len())
        && region.bytes().all(|b| b.is_ascii_alphabetic());
    fits.then_some(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_follow_their_text() {
        let vocabulary = Vocabulary::new("<unk>\n▁Hal\nlo\n<de-DE>\n▁<en-US>\n▁you\n");
        let part = |text: &str, lang: Option<&str>| Part { text: text.into(), lang: lang.map(str::to_owned) };
        assert_eq!(vocabulary.parts(&[3]), []);
        assert_eq!(vocabulary.parts(&[1, 2]), [part("Hallo", None)]);
        assert_eq!(
            vocabulary.parts(&[1, 0, 2, 3, 5, 4, 1]),
            [part("Hallo", Some("de")), part("you", Some("en")), part("Hal", None)]
        );
        assert_eq!(vocabulary.parts(&[1, 3, 4]), [part("Hal", Some("en"))]);
    }
}
