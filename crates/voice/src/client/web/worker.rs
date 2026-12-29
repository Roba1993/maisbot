//! The web worker that computes.

use std::cell::RefCell;
use std::rc::Rc;

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use js_sys::{Array, Float32Array, Reflect, Uint8Array, WebAssembly};
use wasm_bindgen::prelude::*;
use web_sys::{ErrorEvent, MessageEvent, WorkerOptions, WorkerType};

use crate::client::VoiceError;
use crate::protocol::{FromWorker, In, Out};

/// A module with a single Relaxed SIMD instruction, the only reliable way to ask (from phonon-tts).
const RELAXED_SIMD: [u8; 82] = [
    0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 61, 1, 59, 0, 253, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 253, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 253, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 253, 133, 2, 11,
];

/// The script of the fastest worker the browser can run. Safari lacks Relaxed SIMD, and with it
/// every browser on iOS.
fn script(worker_url: &str) -> String {
    let relaxed = WebAssembly::validate(&Uint8Array::from(RELAXED_SIMD.as_slice()));
    let build = if relaxed == Ok(true) { "relaxed-simd" } else { "simd" };
    format!("{}/{build}/loader.js", worker_url.trim_end_matches('/'))
}

/// A running worker. Dropping it ends it.
pub(crate) struct Worker {
    worker: web_sys::Worker,
    /// Messages wait here until the worker is ready.
    waiting: Rc<RefCell<Option<Vec<JsValue>>>>,
    // JavaScript only refers to the callbacks, Rust has to keep them.
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(ErrorEvent)>,
}

impl Worker {
    /// Starts a worker.
    pub(crate) fn start(worker_url: &str) -> Result<(Self, UnboundedReceiver<Out>), VoiceError> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = web_sys::Worker::new_with_options(&script(worker_url), &options)?;
        let (out, incoming) = unbounded();
        let waiting = Rc::new(RefCell::new(Some(Vec::new())));

        let (queue, to, sender) = (Rc::clone(&waiting), worker.clone(), out.clone());
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let data = event.data();
            if let Some(sound) = data.dyn_ref::<Array>() {
                let [id, work] = [0, 1].map(|place| sound.get(place).as_f64().unwrap_or_default());
                let samples: Float32Array = sound.get(2).unchecked_into();
                let _ = sender.unbounded_send(Out::Sound(id as u32, work, samples.to_vec()));
                return;
            }
            let Some(message) = data.as_string().and_then(|text| serde_json::from_str(&text).ok()) else { return };
            if matches!(message, FromWorker::Ready) {
                for message in queue.take().unwrap_or_default() {
                    let _ = to.post_message(&message);
                }
            }
            let _ = sender.unbounded_send(Out::Message(message));
        });
        let on_error = Closure::<dyn FnMut(ErrorEvent)>::new(move |event: ErrorEvent| {
            // Without a message the worker's file could not be loaded.
            let message = Reflect::get(&event, &"message".into()).ok().and_then(|text| text.as_string());
            let message = message.unwrap_or_else(|| "it could not be loaded".into());
            let _ = out.unbounded_send(Out::Message(FromWorker::Crashed { message }));
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        Ok((Self { worker, waiting, _on_message: on_message, _on_error: on_error }, incoming))
    }

    /// Sends a message, or keeps it until the worker is ready.
    pub(crate) fn send(&self, message: In) {
        let message: JsValue = match message {
            In::Message(message) => serde_json::to_string(&message).unwrap_or_default().into(),
            In::Sound(id, samples) => Array::of2(&id.into(), &Float32Array::from(samples.as_slice())).into(),
        };
        match self.waiting.borrow_mut().as_mut() {
            Some(waiting) => waiting.push(message),
            None => drop(self.worker.post_message(&message)),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.terminate();
    }
}
