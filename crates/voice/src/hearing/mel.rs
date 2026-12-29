//! The sound features the recognition model reads, computed as the sound arrives.
//!
//! Same values as `NemotronAsrStreamingFeatureExtractor` of Hugging Face Transformers: a frame
//! every 10 ms, 128 bands on the Slaney scale, preemphasis 0.97, zeros before the first sample.

use std::f64::consts::PI;
use std::sync::LazyLock;

use super::RATE;

/// Bands per frame.
pub const MELS: usize = 128;
/// The features of 10 ms of sound.
pub type Frame = [f32; MELS];

/// Samples per Fourier transform.
const SIZE: usize = 512;
/// Samples between two frames.
const HOP: usize = 160;
/// Samples under the window.
const WINDOW: usize = 400;
/// How much of the previous sample is subtracted.
const PREEMPHASIS: f64 = 0.97;

/// Values that are the same for every frame.
static TABLES: LazyLock<Tables> = LazyLock::new(Tables::new);

/// Precomputed window, angles and bands.
struct Tables {
    window: [f64; SIZE],
    cos: [f64; SIZE / 2],
    sin: [f64; SIZE / 2],
    /// The first frequency of each band and the weights from there on.
    bands: Vec<(usize, Vec<f64>)>,
}

impl Tables {
    /// Computes the tables.
    fn new() -> Self {
        let mut window = [0.0; SIZE];
        for i in 0..WINDOW {
            window[(SIZE - WINDOW) / 2 + i] = 0.5 - 0.5 * (2.0 * PI * i as f64 / (WINDOW - 1) as f64).cos();
        }
        let angle = |i: usize| -2.0 * PI * i as f64 / SIZE as f64;
        let top = mel_from_hz(f64::from(RATE) / 2.0);
        let edge = |i: usize| hz_from_mel(top * i as f64 / (MELS + 1) as f64);
        let bands = (0..MELS)
            .map(|band| {
                let (low, middle, high) = (edge(band), edge(band + 1), edge(band + 2));
                let weights = (0..=SIZE / 2).map(|k| {
                    let hz = (k * RATE as usize) as f64 / SIZE as f64;
                    let weight = ((hz - low) / (middle - low)).min((high - hz) / (high - middle));
                    weight * 2.0 / (high - low)
                });
                let first = weights.clone().position(|w| w > 0.0).unwrap_or(0);
                (first, weights.skip(first).take_while(|w| *w > 0.0).collect())
            })
            .collect();
        Self { window, cos: std::array::from_fn(|i| angle(i).cos()), sin: std::array::from_fn(|i| angle(i).sin()), bands }
    }

    /// Transforms `re` and `im` in place.
    fn transform(&self, re: &mut [f64; SIZE], im: &mut [f64; SIZE]) {
        let shift = usize::BITS - SIZE.trailing_zeros();
        for i in 0..SIZE {
            let j = i.reverse_bits() >> shift;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= SIZE {
            let (half, step) = (len / 2, SIZE / len);
            for start in (0..SIZE).step_by(len) {
                for k in 0..half {
                    let (a, b) = (start + k, start + k + half);
                    let (cos, sin) = (self.cos[k * step], self.sin[k * step]);
                    let x = re[b] * cos - im[b] * sin;
                    let y = re[b] * sin + im[b] * cos;
                    (re[b], im[b]) = (re[a] - x, im[a] - y);
                    re[a] += x;
                    im[a] += y;
                }
            }
            len *= 2;
        }
    }
}

/// The Slaney scale: linear below 1000 Hz, logarithmic above.
fn mel_from_hz(hz: f64) -> f64 {
    if hz < 1000.0 { hz / (200.0 / 3.0) } else { 15.0 + (hz / 1000.0).ln() / (6.4_f64.ln() / 27.0) }
}

/// The reverse of [`mel_from_hz`].
fn hz_from_mel(mel: f64) -> f64 {
    if mel < 15.0 { mel * (200.0 / 3.0) } else { 1000.0 * (6.4_f64.ln() / 27.0 * (mel - 15.0)).exp() }
}

/// Turns sound into frames piece by piece.
pub struct MelStream {
    previous: f32,
    /// Samples the next frame still needs.
    rest: Vec<f32>,
}

impl Default for MelStream {
    fn default() -> Self {
        Self {
            previous: 0.0,
            // The first frame is centered on the first sample.
            rest: vec![0.0; SIZE / 2],
        }
    }
}

impl MelStream {
    /// Adds samples at 16 kHz and appends the frames that are now complete to `frames`.
    pub fn push(&mut self, samples: &[f32], frames: &mut Vec<Frame>) {
        for &sample in samples {
            let value = f64::from(sample) - PREEMPHASIS * f64::from(self.previous);
            self.rest.push(value as f32);
            self.previous = sample;
        }
        let mut start = 0;
        while let Some(sound) = self.rest.get(start..start + SIZE) {
            frames.push(frame(sound));
            start += HOP;
        }
        self.rest.drain(..start);
    }
}

/// The features of [`SIZE`] samples.
fn frame(sound: &[f32]) -> Frame {
    let tables = &*TABLES;
    let mut re: [f64; SIZE] = std::array::from_fn(|i| f64::from(sound[i]) * tables.window[i]);
    let mut im = [0.0; SIZE];
    tables.transform(&mut re, &mut im);
    std::array::from_fn(|band| {
        let (first, weights) = &tables.bands[band];
        let bins = re[*first..].iter().zip(&im[*first..]);
        let energy: f64 = weights.iter().zip(bins).map(|(weight, (re, im))| weight * (re * re + im * im)).sum();
        (energy + 2_f64.powi(-24)).ln() as f32
    })
}
