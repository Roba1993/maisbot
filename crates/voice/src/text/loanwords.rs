//! English technical terms inside German sentences.

use super::patterns::{group, regex, replace};

regex!(
    LOANWORD,
    r"(?i)(?<!\p{L})(build|backend|frontend|release|deadline|user|account|bug|dashboard|feature|template|queue|cache|client|roadmap|webhook|timeout|commit|merge|reviewen|mergen|file|issue|modeler)(s?)(?!\p{L})"
);

/// The spelling that makes the German model say the word correctly.
///
/// Every spelling was checked by transcribing the result. Words the model already says well
/// (Workflow, Meeting, Update) do not belong here.
fn spelling(word: &str) -> Option<&'static str> {
    Some(match word {
        "build" => "Bild",
        "backend" => "Bäck-End",
        "frontend" => "Frontänd",
        "release" => "Relies",
        "deadline" => "Dädd-Lein",
        "user" => "Juser",
        "account" => "Ekaunt",
        "bug" => "Bagg",
        "dashboard" => "Däschbord",
        "feature" => "Fietscher",
        "template" => "Templeyt",
        "queue" => "Kju",
        "cache" => "Käsch",
        "client" => "Klaient",
        "roadmap" => "Rohdmäpp",
        "webhook" => "Webbhuck",
        "timeout" => "Teimaut",
        "commit" => "Kommitt",
        "merge" => "Mörtsch",
        "reviewen" => "rewjuhen",
        "mergen" => "mörtschen",
        "file" => "Feil",
        "issue" => "Ischju",
        "modeler" => "Moddeler",
        _ => return None,
    })
}

/// Respells English technical terms for the German model.
pub(super) fn loanwords(text: &str) -> String {
    replace(text, &LOANWORD, |m| {
        let word = group(m, 1);
        let spelled = spelling(&word.to_lowercase()).unwrap_or(word);
        format!("{spelled}{}", group(m, 2))
    })
}
