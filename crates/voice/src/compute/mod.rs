//! Turns texts into sound and sound into text. In browsers this is a web worker, in the native app a thread.

mod hear;
mod net;
mod sizes;
mod speak;
mod weights;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod native;
#[cfg(target_arch = "wasm32")]
mod web;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::mpsc::{UnboundedSender, unbounded};
use futures::lock::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use native as platform;
#[cfg(target_arch = "wasm32")]
use web as platform;

use crate::Lang;
use crate::protocol::{FromWorker, ToWorker};
use crate::speech::Engine;
use platform::post;

/// Where the models come from.
#[derive(Clone, Default)]
pub(crate) struct Source {
    models_url: String,
    #[cfg_attr(target_arch = "wasm32", expect(dead_code, reason = "browsers send a cookie"))]
    key: Option<String>,
}

/// The place of a model, empty until it is loaded.
type Slot = Rc<Mutex<Option<Rc<Engine>>>>;

/// What the worker keeps between messages.
#[derive(Default)]
struct State {
    source: RefCell<Source>,
    /// The loaded models. The lock makes a second request wait for a running download.
    engines: RefCell<HashMap<Lang, Slot>>,
    /// The number of the current speech. An older one ends as soon as it sees a newer number.
    turn: Cell<u32>,
    /// Passes work to the recognition, once it was started.
    hearing: RefCell<Option<UnboundedSender<hear::Job>>>,
}

/// Handles a message from the window.
fn handle(state: &Rc<State>, message: ToWorker) {
    match message {
        ToWorker::Init { models_url, key } => *state.source.borrow_mut() = Source { models_url, key },
        ToWorker::LoadVoice { id, lang } => {
            let state = Rc::clone(state);
            platform::spawn(async move {
                finish(id, speak::engine(&state, lang).await.map(drop));
            });
        }
        ToWorker::Speak { id, text, home } => {
            state.turn.set(state.turn.get().wrapping_add(1));
            let state = Rc::clone(state);
            platform::spawn(async move {
                finish(id, speak::speak(&state, id, &text, home).await);
            });
        }
        ToWorker::Stop => state.turn.set(state.turn.get().wrapping_add(1)),
        ToWorker::LoadHearing { id } => listen(state, hear::Job::Load { id }),
        ToWorker::Hear { id, lang } => listen(state, hear::Job::Begin { id, lang }),
        ToWorker::HearEnd => listen(state, hear::Job::End),
    }
}

/// Passes work to the recognition, which handles it one after the other.
fn listen(state: &Rc<State>, job: hear::Job) {
    let mut sender = state.hearing.borrow_mut();
    let sender = sender.get_or_insert_with(|| {
        let (sender, jobs) = unbounded();
        platform::spawn(hear::run(Rc::clone(state), jobs));
        sender
    });
    let _ = sender.unbounded_send(job);
}

/// Reports the end of a request.
fn finish(id: u32, result: Result<(), String>) {
    post(&match result {
        Ok(()) => FromWorker::Done { id },
        Err(message) => FromWorker::Failed { id, message },
    });
}
