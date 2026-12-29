//! The voice and ear of maisbot: speech output and recognition, computed on the device of the user.
//!
//! The crate has two halves:
//!
//! - `client` runs beside the interface. It starts the workers, plays the sound and records the
//!   microphone. An app only uses [`client::Voice`] and [`client::Ear`].
//! - `compute` turns text into sound and sound into text. For browsers it is built separately and
//!   runs in a web worker, in the native app it runs in a thread.
//!
//! It began as the voice of Exolynk; see `NOTICE.md` for the models.

pub mod hearing;
mod lang;
// Only the two halves exchange messages.
#[cfg_attr(not(all(feature = "client", feature = "compute")), allow(dead_code))]
mod protocol;

#[cfg(feature = "engine")]
pub mod speech;
#[cfg(feature = "engine")]
pub mod text;

#[cfg(all(feature = "client", any(target_arch = "wasm32", feature = "compute")))]
pub mod client;
#[cfg(feature = "compute")]
mod compute;

pub use lang::Lang;
pub use protocol::SpeakStats;
