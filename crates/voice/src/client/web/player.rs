//! Plays blocks of sound without gaps.

use futures::future::{Either, select};
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AudioBufferSourceNode, AudioContext, AudioContextState};

use crate::client::VoiceError;

/// The sample rate of the speech models in Hz.
const RATE: f32 = 24_000.0;
/// Seconds between computing and playing the first block.
const HEADROOM: f64 = 0.02;
/// Milliseconds to wait for permission to play. Some browsers never answer.
const PERMISSION: u32 = 1500;

/// The way to the speakers.
pub(crate) struct Player {
    context: AudioContext,
}

impl Player {
    /// Creates a player. Has to happen after a click, otherwise browsers block the sound.
    pub(crate) fn new() -> Result<Self, VoiceError> {
        Ok(Self { context: AudioContext::new()? })
    }

    /// Asks the browser for permission to play.
    pub(crate) fn wake(&self) {
        // The answer shows in the state of the context.
        let _ = self.context.resume();
    }

    /// Waits for the permission.
    pub(crate) async fn ready(&self) -> Result<(), VoiceError> {
        if self.context.state() != AudioContextState::Running {
            let resumed = JsFuture::from(self.context.resume()?);
            if let Either::Left((Err(error), _)) = select(resumed, TimeoutFuture::new(PERMISSION)).await {
                return Err(error.into());
            }
        }
        if self.context.state() != AudioContextState::Running {
            return Err(VoiceError::SoundBlocked);
        }
        Ok(())
    }

    /// Begins a new speech.
    pub(crate) fn track(&self) -> Result<Track<'_>, VoiceError> {
        Ok(Track { player: self, sources: Vec::new(), end: 0.0, seconds: 0.0, gaps: 0 })
    }
}

/// The sound of one speech. Dropping it stops the sound.
pub(crate) struct Track<'p> {
    player: &'p Player,
    sources: Vec<(f64, AudioBufferSourceNode)>,
    end: f64,
    /// Seconds of sound so far.
    pub(crate) seconds: f64,
    /// How often a block came too late.
    gaps: u32,
}

impl Track<'_> {
    /// Appends a block.
    pub(crate) fn push(&mut self, sound: &[f32]) -> Result<(), VoiceError> {
        let context = &self.player.context;
        let buffer = context.create_buffer(1, sound.len() as u32, RATE)?;
        buffer.copy_to_channel(sound, 0)?;
        let source = context.create_buffer_source()?;
        source.set_buffer(Some(&buffer));
        source.connect_with_audio_node(&context.destination())?;

        let now = context.current_time();
        let start = self.end.max(now + HEADROOM);
        if start > self.end && self.end > 0.0 {
            self.gaps += 1;
        }
        source.start_with_when(start)?;
        self.end = start + buffer.duration();
        self.seconds += buffer.duration();
        self.sources.retain(|(end, _)| *end > now);
        self.sources.push((self.end, source));
        Ok(())
    }

    /// How often a block came too late.
    pub(crate) fn gaps(&self) -> u32 {
        self.gaps
    }

    /// Milliseconds until the last block has been played.
    pub(crate) fn remaining(&self) -> u32 {
        let seconds = (self.end - self.player.context.current_time()).max(0.0);
        (seconds * 1000.0) as u32 + 60
    }
}

impl Drop for Track<'_> {
    fn drop(&mut self) {
        for (_, source) in &self.sources {
            // Fails only for sound that already ended.
            #[allow(deprecated)]
            let _ = source.stop();
            let _ = source.disconnect();
        }
    }
}
