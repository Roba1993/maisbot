//! The window side: starts the workers, plays the voice and records the microphone.

mod connection;
mod ear;
mod error;
#[cfg(not(target_arch = "wasm32"))]
mod native;
mod voice;
#[cfg(target_arch = "wasm32")]
mod web;

use std::rc::Rc;

use futures::future::LocalBoxFuture;
#[cfg(not(target_arch = "wasm32"))]
use native as platform;
#[cfg(target_arch = "wasm32")]
use web as platform;

use crate::Lang;

pub use ear::{Ear, EarEvent, Source};
pub use error::VoiceError;
pub use voice::{Voice, VoiceEvent};

/// Runs work beside the interface, on its thread.
pub type Spawn = Rc<dyn Fn(LocalBoxFuture<'static, ()>)>;

/// Where the parts are, and who uses them.
#[derive(Clone)]
pub struct Place {
    /// The folder with the workers. Only browsers need it.
    pub worker_url: String,
    /// The folder with `pocket-de-1`, `nemotron-3` and so on, as absolute address.
    pub models_url: String,
    /// The login of the native app for the models. Browsers send a cookie.
    pub key: Option<String>,
    /// The user's language, for texts that could be in several. English is always understood too.
    pub lang: Lang,
    pub spawn: Spawn,
}
