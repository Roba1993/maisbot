//! Converts the microphone's sample rate.

use super::RATE;

/// Converts sound to 16 kHz by averaging, which is good enough for speech.
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Input that the next output still needs.
    rest: Vec<f32>,
    /// Where the next output begins in `rest`.
    position: f64,
}

impl Resampler {
    /// Converts from `rate` in Hz.
    pub fn new(rate: f32) -> Self {
        Self { step: f64::from(rate) / f64::from(RATE), rest: Vec::new(), position: 0.0 }
    }

    /// Adds samples and returns the converted ones that are complete.
    pub fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        if self.step == 1.0 {
            return samples.to_vec();
        }
        self.rest.extend_from_slice(samples);
        let mut out = Vec::with_capacity((samples.len() as f64 / self.step) as usize + 1);
        while self.position + self.step + 1.0 <= self.rest.len() as f64 {
            let (from, to) = (self.position, self.position + self.step);
            let (mut sum, mut width) = (0.0, 0.0);
            let window = self.rest.iter().enumerate();
            let first = from as usize;
            for (k, sample) in window.take(to.ceil() as usize).skip(first) {
                let covered = (k as f64 + 1.0).min(to) - (k as f64).max(from);
                sum += f64::from(*sample) * covered;
                width += covered;
            }
            out.push((sum / width) as f32);
            self.position = to;
        }
        let used = self.position as usize;
        self.rest.drain(..used);
        self.position -= used as f64;
        out
    }
}
