//! Turns an answer into pieces the speech model can read.

mod loanwords;
mod markdown;
mod numbers;
mod patterns;
mod pieces;
mod romance;
mod romance_numbers;
mod split;
mod spoken;
mod words;

pub use markdown::plain;
pub use pieces::{Piece, pieces};
pub use split::{Part, split_languages};
pub use spoken::spoken;
