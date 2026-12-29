//! Turns the frames of the model into blocks of sound, ready to be played.

use crate::Lang;

/// Frames (80 ms each) per block: small at first for a quick start, then larger.
const FRAMES: [usize; 4] = [3, 3, 4, 6];
/// Samples above this level count as sound.
const SILENCE: f32 = 0.012;
/// Seconds of silence kept before the first sound of a piece.
const LEAD: f32 = 0.08;

/// Collects frames, raises the volume and shortens silence between pieces.
pub struct Blocks {
    rate: f32,
    collected: Vec<f32>,
    frames: usize,
    sent: usize,
    louder: f32,
    quiet: bool,
}

impl Blocks {
    /// Starts with an empty block. `rate` is the sample rate in Hz.
    pub fn new(rate: usize) -> Self {
        Self { rate: rate as f32, collected: Vec::new(), frames: 0, sent: 0, louder: 1.0, quiet: true }
    }

    /// Begins the next piece of text.
    pub fn begin(&mut self, lang: Lang) {
        // Jürgen speaks softly by nature, the English model a little more so.
        self.louder = match lang {
            Lang::De | Lang::Fr | Lang::It => 3.0,
            Lang::En => 3.6,
        };
        self.quiet = true;
    }

    /// Adds a frame and returns a block once enough has been collected.
    pub fn push(&mut self, frame: &[f32]) -> Option<Vec<f32>> {
        self.collected.extend(frame.iter().map(|sample| soft_limit(sample * self.louder)));
        self.frames += 1;
        if self.frames < FRAMES[self.sent.min(FRAMES.len() - 1)] {
            return None;
        }
        self.take(None)
    }

    /// Ends the piece `say` and returns what is left of it, followed by a suitable pause.
    pub fn finish(&mut self, say: &str) -> Option<Vec<f32>> {
        let pause = if say.ends_with(['.', '!', '?', ':']) { 0.3 } else { 0.08 };
        self.take(Some(pause))
    }

    /// Hands out the collected sound. The models add up to two seconds of silence around a piece,
    /// which sounds halting in the middle of a sentence, so only a short pause stays.
    fn take(&mut self, pause: Option<f32>) -> Option<Vec<f32>> {
        let mut block = std::mem::take(&mut self.collected);
        self.frames = 0;
        let loud = |sample: &f32| sample.abs() > SILENCE;
        if let Some(pause) = pause {
            let end = block.iter().rposition(loud).map_or(0, |last| last + 1);
            block.truncate(end + (pause * self.rate) as usize);
        }
        if self.quiet {
            let first = block.iter().position(loud)?;
            block.drain(..first.saturating_sub((LEAD * self.rate) as usize));
        }
        if block.is_empty() {
            return None;
        }
        self.quiet = false;
        self.sent += 1;
        Some(block)
    }
}

/// Bends samples above 0.7 so that loud passages do not clip.
fn soft_limit(sample: f32) -> f32 {
    let level = sample.abs();
    if level <= 0.7 {
        return sample;
    }
    (0.7 + 0.3 * ((level - 0.7) / 0.3).tanh()).copysign(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of 80 ms at 1000 Hz with a constant level.
    fn frame(level: f32) -> [f32; 80] {
        [level; 80]
    }

    #[test]
    fn silence_before_the_first_sound_is_shortened() {
        let mut blocks = Blocks::new(1000);
        blocks.begin(Lang::De);
        for _ in 0..3 {
            assert_eq!(blocks.push(&frame(0.0)), None);
        }
        blocks.push(&frame(0.0));
        blocks.push(&frame(0.0));
        let block = blocks.push(&frame(0.1)).unwrap();
        assert_eq!(block.len(), 160);
        assert_eq!(block[79], 0.0);
        assert!(block[80] > 0.29);
    }

    #[test]
    fn the_pause_after_a_sentence_is_longer() {
        for (say, expected) in [("Ja.", 380), ("Ja,", 160)] {
            let mut blocks = Blocks::new(1000);
            blocks.begin(Lang::De);
            blocks.push(&frame(0.1));
            blocks.sent = 3;
            for _ in 0..4 {
                blocks.push(&frame(0.0));
            }
            assert_eq!(blocks.finish(say).unwrap().len(), expected);
        }
    }

    #[test]
    fn loud_samples_do_not_clip() {
        assert_eq!(soft_limit(-0.5), -0.5);
        assert!(soft_limit(5.0) <= 1.0);
        assert!(soft_limit(-5.0) >= -1.0);
    }
}
