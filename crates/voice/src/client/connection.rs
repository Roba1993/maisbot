//! The connection to the worker.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use super::{Place, VoiceError, platform};
use crate::Lang;
use crate::protocol::{FromWorker, In, Model, Out, ToWorker};

/// What the worker answers to a request.
pub(super) enum Reply {
    /// The recognition is loaded, if there is a graphics unit.
    HearingLoaded(bool),
    /// The text of a sentence so far, with the milliseconds of computing and of sound.
    Heard { text: String, work_ms: f64, sound_ms: f64 },
    /// All voices are loaded.
    Speaking(Vec<Lang>),
    /// A block of sound and the milliseconds it took to compute.
    Sound(Vec<f32>, f64),
    /// The request is complete.
    Done,
    /// The request failed.
    Failed(VoiceError),
}

/// What the worker tells without being asked.
pub(super) enum Notice {
    /// Bytes downloaded so far.
    Progress { model: Model, loaded: f64, total: f64 },
    /// A remark for the log.
    Note(String),
}

/// Receives notices.
type Listener = Rc<dyn Fn(Notice)>;

/// A running worker.
pub(super) struct Connection {
    /// Taken away after a breakdown.
    worker: RefCell<Option<platform::Worker>>,
    requests: RefCell<HashMap<u32, UnboundedSender<Reply>>>,
    next: Cell<u32>,
    listener: Listener,
}

impl Connection {
    /// Starts a worker.
    pub(super) fn start(place: &Place, listener: Listener) -> Result<Rc<Self>, VoiceError> {
        let (worker, mut incoming) = platform::Worker::start(&place.worker_url)?;
        let connection =
            Rc::new(Self { worker: RefCell::new(Some(worker)), requests: RefCell::default(), next: Cell::new(0), listener });
        let weak = Rc::downgrade(&connection);
        (place.spawn)(Box::pin(async move {
            while let Some(out) = incoming.next().await {
                let Some(connection) = weak.upgrade() else { return };
                connection.receive(out);
            }
            if let Some(connection) = weak.upgrade() {
                connection.fail("it stopped");
            }
        }));
        let models_url = place.models_url.trim_end_matches('/').to_owned();
        connection.send(ToWorker::Init { models_url, key: place.key.clone() });
        Ok(connection)
    }

    /// Whether the worker broke down.
    pub(super) fn is_broken(&self) -> bool {
        self.worker.borrow().is_none()
    }

    /// Sends a request. `message` receives its number. Dropping the receiver ends the interest in
    /// the answers.
    pub(super) fn request(&self, message: impl FnOnce(u32) -> ToWorker) -> UnboundedReceiver<Reply> {
        let id = self.next.get().wrapping_add(1);
        self.next.set(id);
        let (sender, receiver) = unbounded();
        if self.is_broken() {
            // Nobody would ever answer.
            let _ = sender.unbounded_send(Reply::Failed(VoiceError::Worker("it stopped".into())));
            return receiver;
        }
        self.requests.borrow_mut().insert(id, sender);
        self.send(message(id));
        receiver
    }

    /// Sends a message.
    pub(super) fn send(&self, message: ToWorker) {
        self.pass(In::Message(message));
    }

    /// Sends sound for a request.
    pub(super) fn send_sound(&self, id: u32, samples: Vec<f32>) {
        self.pass(In::Sound(id, samples));
    }

    fn pass(&self, message: In) {
        if let Some(worker) = &*self.worker.borrow() {
            worker.send(message);
        }
    }

    /// Handles a message from the worker.
    fn receive(&self, out: Out) {
        let message = match out {
            Out::Sound(id, work_ms, samples) => return self.reply(id, Reply::Sound(samples, work_ms)),
            Out::Message(message) => message,
        };
        match message {
            FromWorker::Ready => {}
            FromWorker::Progress { model, loaded, total } => (self.listener)(Notice::Progress { model, loaded, total }),
            FromWorker::Note { text } => (self.listener)(Notice::Note(text)),
            FromWorker::HearingLoaded { id, gpu } => self.close(id, Reply::HearingLoaded(gpu)),
            FromWorker::Heard { id, text, work_ms, sound_ms } => self.reply(id, Reply::Heard { text, work_ms, sound_ms }),
            FromWorker::Speaking { id, langs } => self.reply(id, Reply::Speaking(langs)),
            FromWorker::Done { id } => self.close(id, Reply::Done),
            FromWorker::Failed { id, message } => self.close(id, Reply::Failed(VoiceError::Model(message))),
            FromWorker::Crashed { message } => self.fail(&message),
        }
    }

    /// Passes an answer on, if someone still waits for it.
    fn reply(&self, id: u32, reply: Reply) {
        if let Some(sender) = self.requests.borrow().get(&id) {
            let _ = sender.unbounded_send(reply);
        }
    }

    /// Passes the last answer of a request on.
    fn close(&self, id: u32, reply: Reply) {
        self.reply(id, reply);
        self.requests.borrow_mut().remove(&id);
    }

    /// Ends all requests after a breakdown.
    fn fail(&self, message: &str) {
        self.worker.take();
        for (_, sender) in self.requests.take() {
            let _ = sender.unbounded_send(Reply::Failed(VoiceError::Worker(message.to_owned())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_worker_answers_at_once() {
        let listener: Listener = Rc::new(|_| ());
        let broken = Connection { worker: RefCell::default(), requests: RefCell::default(), next: Cell::new(0), listener };
        let mut replies = broken.request(|id| ToWorker::LoadHearing { id });
        assert!(matches!(replies.try_recv(), Ok(Reply::Failed(VoiceError::Worker(_)))));
        assert!(replies.try_recv().is_err());
    }
}
