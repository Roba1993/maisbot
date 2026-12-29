//! Finds out when someone speaks and cuts the sound into sentences.

use std::collections::VecDeque;

use super::RATE;

/// Samples that are judged together, 32 ms.
const BLOCK: usize = 512;
/// Milliseconds per block.
const BLOCK_MS: f64 = BLOCK as f64 * 1000.0 / RATE as f64;
/// Blocks kept from before the detected start, 0.38 s. Soft first sounds would get lost otherwise.
const BEFORE: usize = 12;
/// Blocks handed on together.
const TOGETHER: usize = 5;
/// Milliseconds of sound that count as start.
const START_MS: f64 = 90.0;
/// Milliseconds of silence that count as end.
const END_MS: f64 = 800.0;

/// What happens in the sound.
#[derive(Debug, Clone, PartialEq)]
pub enum SegmentEvent {
    /// Someone begins to speak.
    Start,
    /// More sound of the current sentence.
    Sound(Vec<f32>),
    /// The sentence is over.
    End,
}

/// Compares the volume with the background noise.
pub struct Segmenter {
    /// Volume of the background.
    floor: f64,
    volume: f64,
    speaking: bool,
    loud_ms: f64,
    quiet_ms: f64,
    /// Samples that do not fill a block yet.
    rest: Vec<f32>,
    before: VecDeque<Vec<f32>>,
    ready: Vec<f32>,
}

impl Default for Segmenter {
    fn default() -> Self {
        Self {
            floor: 0.002,
            volume: 0.0,
            speaking: false,
            loud_ms: 0.0,
            quiet_ms: 0.0,
            rest: Vec::new(),
            before: VecDeque::new(),
            ready: Vec::new(),
        }
    }
}

impl Segmenter {
    /// Adds samples at 16 kHz.
    pub fn push(&mut self, samples: &[f32]) -> Vec<SegmentEvent> {
        self.rest.extend_from_slice(samples);
        let mut events = Vec::new();
        let rest = std::mem::take(&mut self.rest);
        let (blocks, incomplete) = rest.as_chunks::<BLOCK>();
        self.rest = incomplete.to_vec();
        for block in blocks {
            self.block(block, &mut events);
        }
        events
    }

    /// Ends the recording. A little silence is added, so that the last word is not cut off.
    pub fn finish(&mut self) -> Vec<SegmentEvent> {
        let mut events = self.push(&vec![0.0; RATE as usize * 2 / 5]);
        if self.speaking {
            self.speaking = false;
            self.hand_on(&mut events);
            events.push(SegmentEvent::End);
        }
        events
    }

    /// The volume from 0 to 1, for a level display.
    pub fn level(&self) -> f64 {
        (self.volume.sqrt() * 2.2).min(1.0)
    }

    /// Whether someone is speaking.
    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    /// Handles a block.
    fn block(&mut self, block: &[f32], events: &mut Vec<SegmentEvent>) {
        let was_speaking = self.speaking;
        self.judge(block);
        if self.speaking && !was_speaking {
            events.push(SegmentEvent::Start);
            self.ready = self.before.iter().flatten().copied().collect();
            self.ready.extend_from_slice(block);
        } else if was_speaking {
            self.ready.extend_from_slice(block);
        }
        if was_speaking && !self.speaking {
            self.hand_on(events);
            events.push(SegmentEvent::End);
        } else if self.ready.len() >= TOGETHER * BLOCK {
            self.hand_on(events);
        }
        self.before.push_back(block.to_vec());
        if self.before.len() > BEFORE {
            self.before.pop_front();
        }
    }

    /// Hands the collected sound on.
    fn hand_on(&mut self, events: &mut Vec<SegmentEvent>) {
        if !self.ready.is_empty() {
            events.push(SegmentEvent::Sound(std::mem::take(&mut self.ready)));
        }
    }

    /// Decides whether someone is speaking.
    fn judge(&mut self, block: &[f32]) {
        let energy: f64 = block.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
        self.volume = (energy / block.len() as f64).sqrt();
        if self.volume < self.floor {
            self.floor = self.floor * 0.7 + self.volume * 0.3;
        } else if !self.speaking {
            self.floor = (self.floor * 0.98 + self.volume * 0.02).min(0.03);
        }
        // Going on speaking takes less than beginning to.
        let limit = if self.speaking { (self.floor * 2.0).max(0.003) } else { (self.floor * 3.0).max(0.005) };
        if self.volume > limit {
            self.loud_ms += BLOCK_MS;
            self.quiet_ms = 0.0;
        } else {
            self.quiet_ms += BLOCK_MS;
            self.loud_ms = 0.0;
        }
        if !self.speaking && self.loud_ms >= START_MS {
            self.speaking = true;
        } else if self.speaking && self.quiet_ms >= END_MS {
            self.speaking = false;
        }
    }
}
