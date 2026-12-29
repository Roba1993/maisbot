//! Plays blocks of sound without gaps.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use super::system;
use crate::client::VoiceError;

/// The sample rate of the speech models in Hz.
const RATE: f32 = 24_000.0;
/// Milliseconds until sound that was handed over can be heard.
const DELAY: u32 = 150;

/// The way to the speakers.
pub(crate) struct Player;

impl Player {
    pub(crate) fn new() -> Result<Self, VoiceError> {
        Ok(Self)
    }

    /// Only browsers have to be asked.
    pub(crate) fn wake(&self) {}

    pub(crate) async fn ready(&self) -> Result<(), VoiceError> {
        Ok(())
    }

    /// Begins a new speech.
    pub(crate) fn track(&self) -> Result<Track, VoiceError> {
        let device = cpal::default_host().default_output_device().ok_or(VoiceError::NoSpeaker)?;
        let config = device.default_output_config().map_err(system)?;
        let format = config.sample_format();
        let config = config.config();
        // Lets the app be tested without disturbing anybody.
        let silent = std::env::var_os("MAISBOT_VOICE_SILENT").is_some();
        let queue = Arc::new(Mutex::new(Queue { silent, ..Queue::default() }));
        let sound = Arc::clone(&queue);
        let stream = match format {
            SampleFormat::F32 => open::<f32>(&device, config, sound),
            SampleFormat::I32 => open::<i32>(&device, config, sound),
            SampleFormat::I16 => open::<i16>(&device, config, sound),
            SampleFormat::U16 => open::<u16>(&device, config, sound),
            other => return Err(VoiceError::System(format!("speakers with {other} are not supported"))),
        }?;
        stream.play().map_err(system)?;
        Ok(Track { queue, _stream: stream, seconds: 0.0 })
    }
}

/// Opens the speakers.
fn open<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    queue: Arc<Mutex<Queue>>,
) -> Result<Stream, VoiceError> {
    let channels = usize::from(config.channels);
    let step = RATE / config.sample_rate as f32;
    let write = move |target: &mut [T], _: &cpal::OutputCallbackInfo| {
        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
        for frame in target.chunks_mut(channels) {
            frame.fill(T::from_sample(queue.next(step)));
        }
    };
    let failed = |error| eprintln!("speakers: {error}");
    device.build_output_stream(&config, write, failed, None).map_err(system)
}

/// Sound on its way to the speakers.
#[derive(Default)]
struct Queue {
    samples: VecDeque<f32>,
    /// Between the second and the third sample, from 0 to 1.
    position: f32,
    playing: bool,
    silent: bool,
    gaps: u32,
}

impl Queue {
    /// The next sample for the speakers, on a smooth curve through its neighbours.
    fn next(&mut self, step: f32) -> f32 {
        while self.position >= 1.0 {
            self.samples.pop_front();
            self.position -= 1.0;
        }
        let place = |place| self.samples.get(place).copied();
        let (Some(a), Some(b), Some(c), Some(d)) = (place(0), place(1), place(2), place(3)) else {
            if std::mem::take(&mut self.playing) {
                self.gaps += 1;
            }
            return 0.0;
        };
        self.playing = true;
        if self.silent {
            self.position += step;
            return 0.0;
        }
        let x = self.position;
        self.position += step;
        b + 0.5 * x * (c - a + x * (2.0 * a - 5.0 * b + 4.0 * c - d + x * (3.0 * (b - c) + d - a)))
    }
}

/// The sound of one speech. Dropping it stops the sound.
pub(crate) struct Track {
    queue: Arc<Mutex<Queue>>,
    _stream: Stream,
    /// Seconds of sound so far.
    pub(crate) seconds: f64,
}

impl Track {
    /// Appends a block.
    pub(crate) fn push(&mut self, sound: &[f32]) -> Result<(), VoiceError> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).samples.extend(sound);
        self.seconds += sound.len() as f64 / f64::from(RATE);
        Ok(())
    }

    /// How often a block came too late.
    pub(crate) fn gaps(&self) -> u32 {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).gaps
    }

    /// Milliseconds until the last block has been played.
    pub(crate) fn remaining(&self) -> u32 {
        let waiting = self.queue.lock().unwrap_or_else(PoisonError::into_inner).samples.len();
        (waiting as f32 / RATE * 1000.0) as u32 + DELAY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Silence cannot be heard, but takes the same way as a voice.
    #[test]
    #[ignore = "needs speakers"]
    fn sound_reaches_the_speakers() {
        let mut track = Player.track().unwrap();
        track.push(&[0.0; 12_000]).unwrap();
        assert_eq!(track.remaining(), 500 + DELAY);
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!((DELAY + 1..500).contains(&track.remaining()), "{}", track.remaining());
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!((track.remaining(), track.gaps()), (DELAY, 1));
    }

    #[test]
    fn sound_is_fitted_to_the_speakers() {
        let mut queue = Queue::default();
        assert_eq!((queue.next(0.5), queue.gaps), (0.0, 0));
        queue.samples.extend((0..100).map(|i| i as f32));
        let played: Vec<_> = (0..190).map(|_| queue.next(0.5)).collect();
        for (i, sample) in played.iter().enumerate() {
            assert!((sample - 1.0 - i as f32 / 2.0).abs() < 1e-3, "{i}: {sample}");
        }
        let rest: Vec<_> = (0..20).map(|_| queue.next(0.5)).collect();
        assert_eq!((rest[19], queue.gaps), (0.0, 1));
    }
}
