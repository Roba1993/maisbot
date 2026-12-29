//! What the client needs from the browser.

mod microphone;
mod player;
mod worker;

use wasm_bindgen::{JsCast, JsValue};

pub(crate) use microphone::Microphone;
pub(crate) use player::Player;
pub(crate) use worker::Worker;

use super::VoiceError;

/// Waits.
pub(crate) async fn sleep(milliseconds: u32) {
    gloo_timers::future::TimeoutFuture::new(milliseconds).await;
}

impl From<JsValue> for VoiceError {
    fn from(error: JsValue) -> Self {
        Self::System(match error.dyn_ref::<js_sys::Error>() {
            Some(error) => String::from(error.message()),
            None => format!("{error:?}"),
        })
    }
}
