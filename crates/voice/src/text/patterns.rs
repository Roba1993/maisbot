//! Small helpers around regular expressions.

use fancy_regex::{Captures, Regex};

/// Compiles a pattern that is part of the source code.
///
/// Every pattern is compiled by the tests, so a broken one cannot reach a release.
pub(super) fn pattern(source: &str) -> Regex {
    #[allow(clippy::expect_used)]
    Regex::new(source).expect("pattern in the source code is valid")
}

/// Declares a regular expression that is compiled on first use.
macro_rules! regex {
    ($name:ident, $source:expr) => {
        static $name: std::sync::LazyLock<fancy_regex::Regex> = std::sync::LazyLock::new(|| super::patterns::pattern($source));
    };
}
pub(super) use regex;

/// Replaces every match. A pattern that exceeds the matcher's limits leaves the text as it is.
pub(super) fn replace(text: &str, regex: &Regex, with: impl Fn(&Captures) -> String) -> String {
    regex
        .try_replacen(text, 0, |found: &Captures| with(found))
        .map(|replaced| replaced.into_owned())
        .unwrap_or_else(|_| text.to_owned())
}

/// The text of a group, empty if the group did not take part in the match.
pub(super) fn group<'t>(found: &Captures<'t>, index: usize) -> &'t str {
    found.get(index).map_or("", |group| group.as_str())
}

/// Tests a pattern, treating a matcher failure as "no".
pub(super) fn matches(regex: &Regex, text: &str) -> bool {
    regex.is_match(text).unwrap_or(false)
}
