//! Everything around speech recognition that needs neither a browser nor a model.

mod mel;
mod resample;
mod segments;
mod tokens;

pub use mel::{Frame, MELS, MelStream};
pub use resample::Resampler;
pub use segments::{SegmentEvent, Segmenter};
pub use tokens::{Part, Vocabulary};

/// The sample rate the recognition works with, in Hz.
pub const RATE: u32 = 16_000;
