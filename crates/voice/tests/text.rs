//! Compares the text preparation with recorded results. They come from the JavaScript version it
//! replaced, except where tables, brackets and technical terms are read better by now.
#![cfg(feature = "engine")]

use maisbot_voice::Lang;
use maisbot_voice::text::{Piece, pieces, plain, spoken};
use serde::Deserialize;

/// A text and what is expected of it.
#[derive(Deserialize)]
struct Case {
    text: String,
    plain: String,
    spoken: String,
    pieces: Vec<Piece>,
}

/// Counts and prints the texts for which the two versions differ.
fn differences<T: PartialEq + std::fmt::Debug>(name: &str, run: impl Fn(&Case) -> (T, T)) -> usize {
    let cases: Vec<Case> = serde_json::from_str(include_str!("data/expected.json")).unwrap();
    let wrong: Vec<_> = cases.iter().map(|case| (case, run(case))).filter(|(_, (new, old))| new != old).collect();
    for (case, (new, old)) in wrong.iter().take(5) {
        println!("{name}: {:?}\n  new {new:?}\n  old {old:?}", case.text);
    }
    println!("{name}: {} of {} differ", wrong.len(), cases.len());
    wrong.len()
}

#[test]
fn markdown_is_removed_as_before() {
    assert_eq!(differences("plain", |c| (plain(&c.text), c.plain.clone())), 0);
}

#[test]
fn numbers_are_written_as_before() {
    assert_eq!(differences("spoken", |c| (spoken(&c.text), c.spoken.clone())), 0);
}

#[test]
fn answers_are_split_as_before() {
    assert_eq!(differences("pieces", |c| (pieces(&c.text, Lang::De), c.pieces.clone())), 0);
}

/// The languages of the pieces, in order.
fn languages(text: &str, home: Lang) -> Vec<Lang> {
    pieces(text, home).iter().map(|piece| piece.lang).collect()
}

#[test]
fn four_languages_are_told_apart() {
    use Lang::{De, En, Fr, It};
    let cases: [(&str, &[Lang]); 24] = [
        ("La facture est en retard depuis hier.", &[Fr]),
        ("L'imprimante du deuxième étage ne fonctionne plus.", &[Fr]),
        ("La réservation est confirmée.", &[Fr]),
        ("Bonjour !", &[Fr]),
        ("Quels sont les projets en retard ?", &[Fr]),
        ("J'ai créé le ticket et le backlog est à jour.", &[Fr]),
        ("La fattura è scaduta da ieri.", &[It]),
        ("L'ordine non è stato spedito in tempo.", &[It]),
        ("Buongiorno!", &[It]),
        ("Quali progetti sono in ritardo?", &[It]),
        ("La password è scaduta, scegline una nuova.", &[It]),
        ("Il ticket è nel backlog, il release è venerdì.", &[It]),
        ("Die Rechnung ist seit gestern offen.", &[De]),
        ("Das Café am Markt ist geöffnet.", &[De]),
        ("Die Kosten pro Monat sind à 20 Euro kalkuliert.", &[De]),
        ("Frau Rossi aus Milano kommt morgen.", &[De]),
        ("Your order has been shipped.", &[En]),
        ("Please send the résumé to the office.", &[En]),
        ("Der Kunde schreibt: Bonjour, je voudrais annuler ma commande. Soll ich antworten?", &[De, Fr, De]),
        ("Der Kunde schreibt: „Vorrei annullare il mio ordine.“ Soll ich antworten?", &[De, It, De]),
        ("Le client écrit : Your order has been shipped. Dois-je répondre ?", &[Fr, En, Fr]),
        ("Il server risponde: \"Access denied, please sign in again.\" Devi accedere di nuovo.", &[It, En, It]),
        ("Le client écrit : Die Rechnung ist falsch. Dois-je répondre ?", &[Fr, De, Fr]),
        ("Le serveur affiche your session has expired et il faut se reconnecter.", &[Fr, En, Fr]),
    ];
    let wrong: Vec<_> = cases
        .iter()
        .flat_map(|(text, langs)| Lang::ALL.map(|home| (text, home, langs, languages(text, home))))
        .filter(|(_, _, langs, found)| found != *langs)
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Everything that is spoken of an answer to a German user.
fn said(text: &str) -> String {
    let pieces: Vec<_> = pieces(text, Lang::De).into_iter().map(|p| p.say).collect();
    pieces.join(" ")
}

#[test]
fn tables_are_read_as_sentences() {
    let table = "Die Modelle:\n\n| Modell | Beschreibung | Datensätze |\n|---|:-:|--:|\n\
        | **User** | Systembenutzer | 2 |\n| Task | Systemaufgaben. | – |\n\nMehr gibt es nicht.";
    assert_eq!(
        said(table),
        "Die Modelle: Modell, Beschreibung, Datensätze. Juser: Systembenutzer, Datensätze zwei. \
         Task: Systemaufgaben. Mehr gibt es nicht."
    );
    // Without lines at the sides.
    assert_eq!(said("Name | Zahl\n--- | ---\nBirne | 3"), "Name, Zahl. Birne: Zahl drei.");
}

#[test]
fn brackets_are_short_pauses() {
    assert_eq!(
        said("**Benutzer (2):**\n- Ein Benutzer (Person, aktiv) ohne Namen (neu)."),
        "Benutzer, zwei: Ein Benutzer, Person, aktiv, ohne Namen, neu."
    );
}

#[test]
fn identifiers_are_read_as_words() {
    assert_eq!(said("Die Spalten heißen `uuid` und `value_status`."), "Die Spalten heißen U U I D und value status.");
}

#[test]
fn a_single_label_does_not_change_the_voice() {
    assert_eq!(languages("Das ist neu. Right: Die Rechte der Benutzer.", Lang::De), [Lang::De]);
}

#[test]
fn unclear_texts_use_the_language_of_the_user() {
    for home in Lang::ALL {
        assert_eq!(languages("Lynk 4711 ABC.", home), [home]);
    }
}
