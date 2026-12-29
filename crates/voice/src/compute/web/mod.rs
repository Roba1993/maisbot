//! The web worker around the computing.

mod files;
mod storage;

use std::rc::Rc;

use js_sys::{Array, Float32Array, Promise, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
pub(super) use wasm_bindgen_futures::spawn_local as spawn;
use web_sys::{Blob, DedicatedWorkerGlobalScope, FileReaderSync, MessageChannel, MessageEvent};

pub(super) use files::{bytes, load};
pub(super) use storage::{HEARING, VOICE};

use super::{State, handle, hear, listen};
use crate::protocol::FromWorker;

/// A file that the browser keeps outside of the memory.
#[derive(Clone)]
pub(crate) struct File(Blob);

impl File {
    /// Copies the part that begins at `start`.
    pub(super) fn read(&self, start: usize, target: &mut [u8]) -> Result<(), String> {
        let part = files::slice(&self.0, start, start + target.len())?;
        let bytes = FileReaderSync::new().and_then(|file| file.read_as_array_buffer(&part));
        let bytes = Uint8Array::new(&JsValue::from(bytes.map_err(|error| text_of(&error))?));
        if bytes.length() as usize != target.len() {
            return Err("the file is too short".into());
        }
        bytes.copy_to(target);
        Ok(())
    }
}

/// A number that nobody can foresee.
pub(super) fn random() -> u64 {
    (js_sys::Math::random() * f64::from(u32::MAX)) as u64
}

/// Starts the worker and announces when it accepts messages.
#[wasm_bindgen(start)]
pub fn start() {
    // A panic leaves the worker unusable. The window has to know, to start a new one.
    std::panic::set_hook(Box::new(|panic| {
        post(&FromWorker::Crashed { message: panic.to_string() });
    }));
    let state = Rc::new(State::default());
    let handler = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        if let Some(sound) = event.data().dyn_ref::<Array>() {
            let samples: Float32Array = sound.get(1).unchecked_into();
            let id = sound.get(0).as_f64().unwrap_or_default() as u32;
            listen(&state, hear::Job::Sound(id, samples.to_vec()));
            return;
        }
        let message = event.data().as_string();
        let Some(message) = message.and_then(|text| serde_json::from_str(&text).ok()) else {
            return;
        };
        handle(&state, message);
    });
    scope().set_onmessage(Some(handler.as_ref().unchecked_ref()));
    // The handler lives as long as the worker.
    handler.forget();
    post(&FromWorker::Ready);
}

/// Sends a message to the window.
pub(super) fn post(message: &FromWorker) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = scope().post_message(&text.into());
    }
}

/// Sends a block of sound as `[id, milliseconds of computing, samples]`, without copying it.
pub(super) fn post_sound(id: u32, work_ms: f64, samples: &[f32]) {
    let samples = Float32Array::from(samples);
    let buffer = Array::of1(&samples.buffer());
    let message = Array::of3(&id.into(), &work_ms.into(), &samples);
    let _ = scope().post_message_with_transfer(&message, &buffer);
}

/// The global scope of the worker.
fn scope() -> DedicatedWorkerGlobalScope {
    js_sys::global().unchecked_into()
}

/// The time in milliseconds.
pub(super) fn now() -> f64 {
    scope().performance().map_or(0.0, |clock| clock.now())
}

/// A readable text for an error from JavaScript.
fn text_of(error: &JsValue) -> String {
    match error.dyn_ref::<js_sys::Error>() {
        Some(error) => String::from(error.message()),
        None => format!("{error:?}"),
    }
}

/// Gives waiting messages a turn. Unlike a timer it does not cost 4 ms each time.
pub(super) struct Pause(MessageChannel);

impl Pause {
    /// Opens the channel to wait on.
    pub(super) fn new() -> Result<Self, String> {
        MessageChannel::new().map(Self).map_err(|error| text_of(&error))
    }

    /// Waits until other messages were handled.
    pub(super) async fn wait(&self) {
        let message = Promise::new(&mut |resolve, _| {
            self.0.port1().set_onmessage(Some(&resolve));
            let _ = self.0.port2().post_message(&JsValue::NULL);
        });
        let _ = JsFuture::from(message).await;
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        self.0.port1().close();
    }
}
