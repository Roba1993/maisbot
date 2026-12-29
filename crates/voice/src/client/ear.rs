//! the ear, as an app uses it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::StreamExt;
use futures::channel::oneshot;
use futures::future::join_all;

use super::connection::{Connection, Notice, Reply};
use super::platform::Microphone;
use super::{Place, VoiceError};
use crate::hearing::{SegmentEvent, Segmenter};
use crate::protocol::ToWorker;

/// Something the app may want to show.
#[derive(Debug, Clone, PartialEq)]
pub enum EarEvent {
    /// Bytes downloaded so far. Only the first time, later the browser has the model.
    Progress { loaded: f64, total: f64 },
    /// The volume from 0 to 1 and whether someone is speaking.
    Level { volume: f64, speaking: bool },
    /// The whole text of the recording so far.
    Text(String),
    /// Computing took `work_ms` for `sound_ms` of sound. Has to stay well below it.
    Load { work_ms: f64, sound_ms: f64 },
    /// A sentence was lost. The recording goes on.
    Failed(VoiceError),
    /// A remark for the log.
    Note(String),
}

/// Where the sound comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Microphone,
    /// Only what the app passes to [`Ear::feed`], for tests.
    App,
}

/// the ear. Cloning gives another handle to the same ear.
///
/// Nothing is started or downloaded before the first use. It has a worker of its own, so that a
/// device with too little memory for the recognition keeps the voice.
#[derive(Clone)]
pub struct Ear(Rc<Inner>);

/// What all handles share.
struct Inner {
    place: Place,
    listener: Rc<dyn Fn(EarEvent)>,
    connection: RefCell<Option<Rc<Connection>>>,
    recording: RefCell<Option<Recording>>,
    /// Set while a recording begins or ends.
    busy: Cell<bool>,
    /// Cleared by a stop that comes before the recording has begun.
    wanted: Cell<bool>,
}

/// A running recording.
struct Recording {
    connection: Rc<Connection>,
    segmenter: Segmenter,
    /// The texts of all sentences.
    texts: Rc<RefCell<Vec<String>>>,
    /// The number of the current sentence.
    sentence: u32,
    /// Answers once a sentence is complete.
    open: Vec<oneshot::Receiver<()>>,
    microphone: Option<Microphone>,
}

impl Ear {
    /// Creates the ear. `listener` receives everything that happens.
    pub fn new(place: Place, listener: impl Fn(EarEvent) + 'static) -> Self {
        Self(Rc::new(Inner {
            place,
            listener: Rc::new(listener),
            connection: RefCell::default(),
            recording: RefCell::default(),
            busy: Cell::new(false),
            wanted: Cell::new(false),
        }))
    }

    /// Loads the model. Returns whether the browser gives access to a graphics unit. Without one
    /// nothing is loaded and the ear cannot hear.
    pub async fn load(&self) -> Result<bool, VoiceError> {
        self.connect().await.map(|(_, gpu)| gpu)
    }

    /// Begins a recording, loading the model first if needed. Does nothing if one is running.
    pub async fn start(&self, source: Source) -> Result<(), VoiceError> {
        if self.is_listening() {
            return Ok(());
        }
        self.0.wanted.set(true);
        // An attempt that was given up in the meantime goes on.
        if self.0.busy.replace(true) {
            return Ok(());
        }
        let result = self.begin(source).await;
        self.0.busy.set(false);
        result
    }

    /// Adds sound at 16 kHz to a recording with [`Source::App`].
    pub fn feed(&self, samples: &[f32]) {
        self.0.hear(samples);
    }

    /// Ends the recording, waits for the last sentence and returns the whole text.
    pub async fn stop(&self) -> String {
        self.0.wanted.set(false);
        let Some(mut recording) = self.0.recording.take() else {
            return String::new();
        };
        self.0.busy.set(true);
        if let Some(microphone) = recording.microphone.take() {
            drop(microphone);
        }
        let events = recording.segmenter.finish();
        self.0.handle(&mut recording, events);
        (self.0.listener)(EarEvent::Level { volume: 0.0, speaking: false });
        join_all(std::mem::take(&mut recording.open)).await;
        self.0.busy.set(false);
        let texts = recording.texts.borrow();
        joined(&texts)
    }

    /// Whether a recording is running.
    pub fn is_listening(&self) -> bool {
        self.0.recording.borrow().is_some()
    }

    /// Starts the recording.
    async fn begin(&self, source: Source) -> Result<(), VoiceError> {
        let (connection, gpu) = self.connect().await?;
        if !gpu {
            return Err(VoiceError::NoGraphics);
        }
        let microphone = match source {
            Source::App => None,
            Source::Microphone => {
                let inner = Rc::downgrade(&self.0);
                let open = Microphone::open(&self.0.place, move |samples| {
                    if let Some(inner) = inner.upgrade() {
                        inner.hear(samples);
                    }
                });
                Some(open.await?)
            }
        };
        if !self.0.wanted.get() {
            return Ok(());
        }
        *self.0.recording.borrow_mut() = Some(Recording {
            connection,
            segmenter: Segmenter::default(),
            texts: Rc::default(),
            sentence: 0,
            open: Vec::new(),
            microphone,
        });
        Ok(())
    }

    /// The worker with the loaded model, started on first use and after a breakdown.
    async fn connect(&self) -> Result<(Rc<Connection>, bool), VoiceError> {
        let connection = {
            let mut slot = self.0.connection.borrow_mut();
            match slot.as_ref().filter(|connection| !connection.is_broken()) {
                Some(connection) => Rc::clone(connection),
                None => {
                    let listener = Rc::clone(&self.0.listener);
                    let notify = move |notice| {
                        listener(match notice {
                            Notice::Progress { loaded, total, .. } => EarEvent::Progress { loaded, total },
                            Notice::Note(text) => EarEvent::Note(text),
                        });
                    };
                    let connection = Connection::start(&self.0.place, Rc::new(notify))?;
                    *slot = Some(Rc::clone(&connection));
                    connection
                }
            }
        };
        let mut replies = connection.request(|id| ToWorker::LoadHearing { id });
        while let Some(reply) = replies.next().await {
            match reply {
                Reply::HearingLoaded(gpu) => return Ok((connection, gpu)),
                Reply::Failed(error) => {
                    // The next attempt starts afresh, with all memory given back.
                    self.0.connection.take();
                    return Err(error);
                }
                _ => {}
            }
        }
        Err(VoiceError::Worker("it stopped answering".into()))
    }
}

impl Inner {
    /// Handles sound of the running recording.
    fn hear(self: &Rc<Self>, samples: &[f32]) {
        let (volume, speaking) = {
            let mut recording = self.recording.borrow_mut();
            let Some(recording) = recording.as_mut() else {
                return;
            };
            let events = recording.segmenter.push(samples);
            self.handle(recording, events);
            let segmenter = &recording.segmenter;
            (segmenter.level(), segmenter.is_speaking())
        };
        (self.listener)(EarEvent::Level { volume, speaking });
    }

    /// Passes sentences to the worker.
    fn handle(self: &Rc<Self>, recording: &mut Recording, events: Vec<SegmentEvent>) {
        for event in events {
            let connection = &recording.connection;
            match event {
                SegmentEvent::Start => self.begin_sentence(recording),
                SegmentEvent::Sound(samples) => {
                    connection.send_sound(recording.sentence, samples);
                }
                SegmentEvent::End => connection.send(ToWorker::HearEnd),
            }
        }
    }

    /// Announces a sentence to the worker and collects its text.
    fn begin_sentence(self: &Rc<Self>, recording: &mut Recording) {
        let lang = self.place.lang;
        let mut number = 0;
        let mut replies = recording.connection.request(|id| {
            number = id;
            ToWorker::Hear { id, lang }
        });
        recording.sentence = number;
        let (done, open) = oneshot::channel();
        recording.open.push(open);
        let texts = Rc::clone(&recording.texts);
        let place = texts.borrow().len();
        texts.borrow_mut().push(String::new());
        let inner = Rc::clone(self);
        (self.place.spawn)(Box::pin(async move {
            while let Some(reply) = replies.next().await {
                match reply {
                    Reply::Heard { text, work_ms, sound_ms } => {
                        texts.borrow_mut()[place] = text;
                        let text = joined(&texts.borrow());
                        (inner.listener)(EarEvent::Load { work_ms, sound_ms });
                        (inner.listener)(EarEvent::Text(text));
                    }
                    Reply::Failed(error) => {
                        // A lost graphics unit does not come back, so the next recording starts
                        // a new worker.
                        inner.connection.take();
                        (inner.listener)(EarEvent::Failed(error));
                        break;
                    }
                    Reply::Done => break,
                    _ => {}
                }
            }
            let _ = done.send(());
        }));
    }
}

/// Joins the texts of all sentences. A single letter is a noise that the model took for speech.
fn joined(texts: &[String]) -> String {
    let texts: Vec<_> = texts.iter().map(String::as_str).filter(|text| text.chars().nth(1).is_some()).collect();
    texts.join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn noises_are_left_out() {
        let texts = ["Erster Satz.", "", "S", "Ja"].map(String::from);
        assert_eq!(super::joined(&texts), "Erster Satz. Ja");
    }
}
