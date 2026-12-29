//! The messages between window and worker.
//!
//! They travel as JSON text. Sound is sent apart from them as a transferred `Float32Array`: to the
//! window as `[id, milliseconds of computing, samples]`, to the worker as `[id, samples]`.

use serde::{Deserialize, Serialize};

use crate::Lang;

/// What goes to the worker.
#[derive(Debug)]
pub(crate) enum In {
    Message(ToWorker),
    /// Sound of the sentence with this number.
    Sound(u32, Vec<f32>),
}

/// What comes back from the worker.
#[derive(Debug)]
pub(crate) enum Out {
    Message(FromWorker),
    /// The request, the milliseconds of computing and the samples.
    Sound(u32, f64, Vec<f32>),
}

/// A message from the window to the worker.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ToWorker {
    /// Tells where the models are. Comes first.
    Init {
        models_url: String,
        /// The login of the native app. Browsers send a cookie.
        key: Option<String>,
    },
    /// Loads the voice of a language.
    LoadVoice { id: u32, lang: Lang },
    /// Speaks a Markdown answer, loading the needed models first. Ends any earlier speech. `home`
    /// is the user's language.
    Speak { id: u32, text: String, home: Lang },
    /// Ends the current speech.
    Stop,
    /// Loads the speech recognition.
    LoadHearing { id: u32 },
    /// Begins a sentence in the user's language or English. Its sound follows.
    Hear { id: u32, lang: Lang },
    /// The sentence is complete.
    HearEnd,
}

/// A message from the worker to the window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum FromWorker {
    /// The worker accepts messages.
    Ready,
    /// Bytes downloaded so far. Not sent for models from the browser's storage.
    Progress { model: Model, loaded: f64, total: f64 },
    /// Something the user need not know, for the log.
    Note { text: String },
    /// All models for this speech are loaded, the sound follows.
    Speaking { id: u32, langs: Vec<Lang> },
    /// The recognition is loaded. Without a graphics unit it cannot keep up, then nothing was loaded.
    HearingLoaded { id: u32, gpu: bool },
    /// The whole text of a sentence so far.
    Heard {
        id: u32,
        text: String,
        /// Milliseconds of computing for the latest piece of sound.
        work_ms: f64,
        /// Milliseconds the piece lasts.
        sound_ms: f64,
    },
    /// The request is complete.
    Done { id: u32 },
    /// The request failed.
    Failed { id: u32, message: String },
    /// The worker can no longer be used.
    Crashed { message: String },
}

/// What is being downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Model {
    Voice(Lang),
    Hearing,
}

/// Measurements of a finished speech.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SpeakStats {
    /// The languages in the order they were spoken.
    pub langs: Vec<Lang>,
    /// Milliseconds until all models were loaded.
    pub load_ms: f64,
    /// Milliseconds from then on until the first sound.
    pub first_ms: f64,
    /// Milliseconds of computing.
    pub work_ms: f64,
    /// Seconds of sound.
    pub seconds: f64,
    /// How often the sound was interrupted because computing took too long.
    pub gaps: u32,
}
