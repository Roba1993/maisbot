//! Recognizes speech while it is being spoken: Nemotron 3.5 ASR Streaming by NVIDIA.

use std::rc::Rc;

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;

use tract_onnx::prelude::TValue;

use super::net::{self, Device, Net};
use super::platform::{self, HEARING, now, post};
use super::{State, finish};
use crate::Lang;
use crate::hearing::{Frame, MELS, MelStream, Part, RATE, Vocabulary};
use crate::protocol::{FromWorker, Model};

/// New frames per step, 560 ms.
const STEP: usize = 56;
/// Milliseconds per step.
const STEP_MS: f64 = STEP as f64 * 10.0;
/// Earlier frames the model sees again in every step.
const AGAIN: usize = 9;
/// Values per output frame of the encoder.
const WIDTH: usize = 1024;
/// The state of the encoder: layers, earlier output frames, and their keys and values.
const ATTENTION: [usize; 4] = [1, 24, 56, 2048];
/// The state of the encoder's convolutions.
const CONVOLUTION: [usize; 4] = [1, 24, 1024, 8];
/// The state of the decoder.
const DECODER: [usize; 3] = [2, 1, 640];
/// The output of the decoder.
const TEXT: [usize; 3] = [1, 1, 640];
/// The piece that means "nothing new".
const BLANK: usize = 13_087;
/// The most pieces per output frame.
const MOST: usize = 10;
/// Seconds of silence added before and after. Without them the model tends to swallow the first
/// word and the final full stop.
const SILENCE: [f32; 2] = [0.4, 1.1];
/// Sentences up to this number of frames are computed again if the language was wrong.
const RETRY: usize = 3000;

/// Which language the model expects, by its own numbers. Zero is English.
#[derive(Clone, Copy)]
enum Expect {
    Any,
    Only(Lang),
}

impl Expect {
    /// The number in NVIDIA's `prompt_dictionary`.
    fn number(self) -> i64 {
        match self {
            Self::Any => 101,
            Self::Only(Lang::De) => 9,
            Self::Only(Lang::En) => 0,
            Self::Only(Lang::Fr) => 8,
            Self::Only(Lang::It) => 15,
        }
    }
}

/// Work for the recognition.
pub(super) enum Job {
    /// Loads the model.
    Load { id: u32 },
    /// Begins a sentence.
    Begin { id: u32, lang: Lang },
    /// More sound of the sentence with this number.
    Sound(u32, Vec<f32>),
    /// Ends the sentence.
    End,
}

/// Handles work one after the other.
pub(super) async fn run(state: Rc<State>, mut jobs: UnboundedReceiver<Job>) {
    let mut model = None;
    let mut sentence = None;
    while let Some(job) = jobs.next().await {
        match job {
            Job::Load { id } => {
                if model.is_none() {
                    // Without the graphics unit the text would fall further and further behind.
                    if let Err(text) = net::prepare().await {
                        post(&FromWorker::Note { text });
                        post(&FromWorker::HearingLoaded { id, gpu: false });
                        continue;
                    }
                    match Recognizer::load(&state).await {
                        Ok(loaded) => model = Some(Rc::new(loaded)),
                        Err(error) => finish(id, Err(error)),
                    }
                }
                if model.is_some() {
                    post(&FromWorker::HearingLoaded { id, gpu: true });
                }
            }
            Job::Begin { id, lang } => {
                sentence = match &model {
                    Some(model) => Sentence::begin(Rc::clone(model), id, lang).map_err(|error| finish(id, Err(error))).ok(),
                    None => {
                        finish(id, Err("the recognition is not loaded".into()));
                        None
                    }
                };
            }
            Job::Sound(id, samples) => {
                let Some(current) = sentence.as_mut().filter(|s| s.id == id) else {
                    continue;
                };
                current.add(&samples);
                if let Err(error) = current.catch_up(false).await {
                    finish(id, Err(error));
                    sentence = None;
                }
            }
            Job::End => {
                if let Some(current) = sentence.take() {
                    let id = current.id;
                    finish(id, current.end().await);
                }
            }
        }
    }
}

/// The three parts of the loaded model.
struct Recognizer {
    /// Understands the sound.
    encoder: Net,
    /// Remembers the text so far.
    decoder: Net,
    /// Chooses the next piece of text from both.
    joint: Net,
    vocabulary: Vocabulary,
}

/// What the model remembers about a sentence.
struct Memory {
    expect: Expect,
    attention: TValue,
    convolution: TValue,
    /// Earlier output frames in `attention`.
    len: TValue,
    decoder: [TValue; 2],
    /// The decoder's output for the latest piece.
    text: TValue,
    ids: Vec<usize>,
}

impl Recognizer {
    /// Loads the model.
    async fn load(state: &State) -> Result<Self, String> {
        let names = [
            "vocab.txt",
            "decoder.onnx",
            "decoder.onnx.data",
            "joint.onnx",
            "joint.onnx.data",
            "encoder.onnx",
            "encoder.onnx.data",
        ];
        let names = names.map(|name| format!("nemotron-3/{name}"));
        let source = state.source.borrow().clone();
        let files = platform::load(HEARING, Model::Hearing, &source, &names).await?;
        let [vocabulary, decoder, decoder_data, joint, joint_data, encoder, encoder_data] = files;

        let vocabulary = platform::bytes(&vocabulary).await?;
        let small = Device::Processor;
        let model = Self {
            encoder: Net::load([&encoder, &encoder_data], Device::Graphics).await?,
            decoder: Net::load([&decoder, &decoder_data], small).await?,
            joint: Net::load([&joint, &joint_data], small).await?,
            vocabulary: Vocabulary::new(&String::from_utf8_lossy(&vocabulary)),
        };
        // A trial run, so that the graphics unit is prepared when the user begins to speak.
        let mut memory = model.memory(Expect::Any)?;
        model.encode(&mut memory, &[0.0; (AGAIN + STEP) * MELS], AGAIN + STEP).await?;
        Ok(model)
    }

    /// An empty memory.
    fn memory(&self, expect: Expect) -> Result<Memory, String> {
        let empty = |dims: &[usize]| net::floats(&vec![0.0; dims.iter().product()], dims);
        let mut memory = Memory {
            expect,
            attention: empty(&ATTENTION)?,
            convolution: empty(&CONVOLUTION)?,
            len: net::int(0, &[1])?,
            decoder: [empty(&DECODER)?, empty(&DECODER)?],
            text: empty(&TEXT)?,
            ids: Vec::new(),
        };
        self.remember(&mut memory, BLANK)?;
        Ok(memory)
    }

    /// Tells the decoder the latest piece.
    fn remember(&self, memory: &mut Memory, id: usize) -> Result<(), String> {
        let [h, c] = memory.decoder.clone();
        let [text, h, c] = self.decoder.run([net::int(id as i64, &[1, 1])?, h, c])?;
        memory.decoder = [h, c];
        // The same values, but the joint expects the axes in another order.
        memory.text = net::floats(net::slice(&text)?, &TEXT)?;
        Ok(())
    }

    /// Runs the encoder and returns its output frames, one after the other.
    async fn encode(&self, memory: &mut Memory, features: &[f32], len: usize) -> Result<Vec<f32>, String> {
        let inputs = [
            net::floats(features, &[1, AGAIN + STEP, MELS])?,
            net::int(len as i64, &[1])?,
            memory.attention.clone(),
            memory.convolution.clone(),
            memory.len.clone(),
            net::int(memory.expect.number(), &[1])?,
        ];
        let [frames, len, attention, convolution, all] = self.encoder.run(inputs)?;
        memory.attention = attention;
        memory.convolution = convolution;
        memory.len = net::int(net::whole(&all)?, &[1])?;
        let mut frames = net::download(&frames).await?;
        frames.truncate(usize::try_from(net::whole(&len)?).unwrap_or(0) * WIDTH);
        Ok(frames)
    }

    /// Recognizes the frames from `at` on, at most [`STEP`] of them.
    async fn step(&self, memory: &mut Memory, frames: &[Frame], at: usize) -> Result<(), String> {
        let end = frames.len().min(at + STEP);
        let mut features = vec![0.0; (AGAIN + STEP) * MELS];
        // There is nothing before the first step, zeros take the place.
        let first = at.saturating_sub(AGAIN);
        let skip = AGAIN + first - at;
        for (target, frame) in features.as_chunks_mut::<MELS>().0.iter_mut().skip(skip).zip(&frames[first..end]) {
            target.copy_from_slice(frame);
        }
        let sound = self.encode(memory, &features, AGAIN + end - at).await?;
        for frame in sound.as_chunks::<WIDTH>().0 {
            let frame = net::floats(frame, &[1, 1, WIDTH])?;
            for _ in 0..MOST {
                let [scores] = self.joint.run([frame.clone(), memory.text.clone()])?;
                let best = best(net::slice(&scores)?);
                if best == BLANK {
                    break;
                }
                memory.ids.push(best);
                self.remember(memory, best)?;
            }
        }
        Ok(())
    }
}

/// The position of the highest value.
fn best(scores: &[f32]) -> usize {
    let mut best = 0;
    for (id, score) in scores.iter().enumerate() {
        if *score > scores[best] {
            best = id;
        }
    }
    best
}

/// A sentence that is being spoken.
struct Sentence {
    model: Rc<Recognizer>,
    id: u32,
    /// The user's language.
    lang: Lang,
    memory: Memory,
    sound: MelStream,
    frames: Vec<Frame>,
    /// Frames already recognized.
    done: usize,
}

impl Sentence {
    /// Begins with silence.
    fn begin(model: Rc<Recognizer>, id: u32, lang: Lang) -> Result<Self, String> {
        let mut sentence = Self {
            memory: model.memory(Expect::Any)?,
            model,
            id,
            lang,
            sound: MelStream::default(),
            frames: Vec::new(),
            done: 0,
        };
        sentence.add_silence(SILENCE[0]);
        Ok(sentence)
    }

    /// Adds samples.
    fn add(&mut self, samples: &[f32]) {
        self.sound.push(samples, &mut self.frames);
    }

    /// Adds silence.
    fn add_silence(&mut self, seconds: f32) {
        self.add(&vec![0.0; (seconds * RATE as f32) as usize]);
    }

    /// Recognizes all complete steps, at the end also the rest.
    async fn catch_up(&mut self, end: bool) -> Result<(), String> {
        while self.frames.len() >= self.done + if end { 1 } else { STEP } {
            let start = now();
            let step = self.model.step(&mut self.memory, &self.frames, self.done);
            step.await?;
            self.done += STEP;
            self.report(&self.parts(), now() - start);
        }
        Ok(())
    }

    /// Finishes the sentence.
    async fn end(mut self) -> Result<(), String> {
        self.add_silence(SILENCE[1]);
        self.catch_up(true).await?;
        // Without a hint the model sometimes takes noise for another language or finds nothing,
        // mostly in short sentences. With the user's language it usually succeeds.
        let known = |part: &Part| match &part.lang {
            Some(lang) => Lang::from_code(lang).is_some(),
            None => true,
        };
        let parts = self.parts();
        let doubtful = parts.is_empty() || !parts.iter().all(known);
        if doubtful && self.frames.len() < RETRY {
            let start = now();
            let mut memory = self.model.memory(Expect::Only(self.lang))?;
            for at in (0..self.frames.len()).step_by(STEP) {
                self.model.step(&mut memory, &self.frames, at).await?;
            }
            // Someone may really have spoken a fifth language. Then this attempt finds nothing, and
            // the first text is better than none.
            if !self.model.vocabulary.parts(&memory.ids).is_empty() {
                self.memory = memory;
                let steps = self.frames.len().div_ceil(STEP) as f64;
                self.report(&self.parts(), (now() - start) / steps);
            }
        }
        Ok(())
    }

    /// The text so far.
    fn parts(&self) -> Vec<Part> {
        self.model.vocabulary.parts(&self.memory.ids)
    }

    /// Sends the text so far to the window.
    fn report(&self, parts: &[Part], work_ms: f64) {
        let texts: Vec<_> = parts.iter().map(|part| part.text.as_str()).collect();
        post(&FromWorker::Heard { id: self.id, text: texts.join(" "), work_ms, sound_ms: STEP_MS });
    }
}
