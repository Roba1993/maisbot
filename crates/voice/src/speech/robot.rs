//! The robot character: the real voice, a little higher and as if from a small speaker.
//!
//! Deliberately without vocoder and distortion. The same code runs in browsers and in the native app.

use std::f32::consts::TAU;

/// Semitones the voice goes up at full strength.
const HIGH: f32 = 5.5;
/// Volume of the echo at full strength.
const RING: f32 = 0.25;
/// Strength of the effect from 0 to 1.
const STRENGTH: f32 = 0.6;
/// Remembered samples, a power of two.
const SIZE: usize = 8192;

/// Changes the pitch of a voice but not its speed: reads the past sound faster and jumps back by whole periods.
struct Pitch {
    past: Vec<f32>,
    written: usize,
    rate: f32,
    ratio: f32,
    /// How far behind the reading is, before and after a jump.
    lag: f32,
    old: f32,
    /// Samples left of the crossfade after a jump.
    fade: usize,
}

impl Pitch {
    fn new(rate: f32, ratio: f32) -> Self {
        Self { past: vec![0.0; SIZE], written: SIZE, rate, ratio, lag: rate * 0.023, old: 0.0, fade: 0 }
    }

    fn sample(&self, position: usize) -> f32 {
        self.past[position % SIZE]
    }

    /// The sound `lag` samples ago, on a smooth curve through its neighbours.
    fn at(&self, lag: f32) -> f32 {
        let whole = lag.ceil();
        let (first, x) = (self.written - whole as usize, whole - lag);
        let [a, b, c, d] = [first - 1, first, first + 1, first + 2].map(|position| self.sample(position));
        b + 0.5 * x * (c - a + x * (2.0 * a - 5.0 * b + 4.0 * c - d + x * (3.0 * (b - c) + d - a)))
    }

    /// The distance of a jump back at which the wave fits best to itself.
    fn jump(&self) -> f32 {
        let samples = |seconds: f32| (self.rate * seconds) as usize;
        let (from, to, half) = (samples(0.0025), samples(0.018), samples(0.0055));
        let start = self.written - self.lag as usize - half;
        let score = |distance: usize, step: usize| {
            let (mut both, mut power) = (0.0, 1e-9_f32);
            for position in (start..start + 2 * half).step_by(step) {
                let earlier = self.sample(position - distance);
                both += self.sample(position) * earlier;
                power += earlier * earlier;
            }
            both / power.sqrt()
        };
        let best = |distances: &mut dyn Iterator<Item = usize>, step| {
            distances
                .map(|distance| (score(distance, step), distance))
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map_or(to, |best| best.1)
        };
        let near = best(&mut (from..=to).step_by(2), 2);
        best(&mut (from.max(near - 2)..=to.min(near + 2)), 1) as f32
    }

    fn next(&mut self, sample: f32) -> f32 {
        // One sample ahead of the reading, so that the curve has all its neighbours.
        self.past[self.written % SIZE] = sample;
        self.written += 1;
        let drift = 1.0 - self.ratio;
        let fade = self.rate * 0.007;
        self.lag += drift;
        if self.fade > 0 {
            self.old += drift;
            let share = self.fade as f32 / fade;
            self.fade -= 1;
            return self.at(self.old) * share + self.at(self.lag) * (1.0 - share);
        }
        if self.lag < self.rate * 0.012 {
            self.old = self.lag;
            self.lag += self.jump();
            self.fade = fade as usize;
            return self.at(self.old);
        }
        self.at(self.lag)
    }
}

/// A second order filter, as audio programs commonly define them.
struct Filter {
    /// Factors of the input, then of the earlier outputs.
    factors: [f32; 5],
    past: [f32; 4],
}

/// The kinds of filters with their loudness in decibels.
enum Kind {
    High,
    Low,
    Peak(f32),
    Shelf(f32),
}

impl Filter {
    fn new(rate: f32, kind: &Kind, frequency: f32) -> Self {
        let (sin, cos) = (TAU * frequency / rate).sin_cos();
        let level = |decibels: f32| 10_f32.powf(decibels / 40.0);
        let edge = sin / 2.0 / 10_f32.powf(0.707 / 20.0);
        let (b, a) = match kind {
            Kind::High => {
                let b = f32::midpoint(1.0, cos);
                ([b, -2.0 * b, b], [1.0 + edge, -2.0 * cos, 1.0 - edge])
            }
            Kind::Low => {
                let b = (1.0 - cos) / 2.0;
                ([b, 2.0 * b, b], [1.0 + edge, -2.0 * cos, 1.0 - edge])
            }
            Kind::Peak(decibels) => {
                let (level, width) = (level(*decibels), sin / 1.6);
                let b = [1.0 + width * level, -2.0 * cos, 1.0 - width * level];
                (b, [1.0 + width / level, -2.0 * cos, 1.0 - width / level])
            }
            Kind::Shelf(decibels) => {
                let level = level(*decibels);
                let (more, less) = (level + 1.0, level - 1.0);
                let slope = 2.0 * level.sqrt() * sin / 2_f32.sqrt();
                let b = [
                    level * (more + less * cos + slope),
                    -2.0 * level * (less + more * cos),
                    level * (more + less * cos - slope),
                ];
                (b, [more - less * cos + slope, 2.0 * (less - more * cos), more - less * cos - slope])
            }
        };
        let factors = [b[0], b[1], b[2], a[1], a[2]].map(|factor| factor / a[0]);
        Self { factors, past: [0.0; 4] }
    }

    fn next(&mut self, x: f32) -> f32 {
        let ([b0, b1, b2, a1, a2], [x1, x2, y1, y2]) = (self.factors, self.past);
        let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        self.past = [x, x1, y, y1];
        y
    }
}

/// Gives a speech the robot character, block by block.
pub struct Robot {
    pitch: Pitch,
    filters: [Filter; 4],
    /// A very short echo, as inside a small case.
    echo: Vec<f32>,
    place: usize,
}

impl Robot {
    /// Begins for a sample rate in Hz.
    pub fn new(rate: usize) -> Self {
        let rate = rate as f32;
        let filter = |kind, frequency| Filter::new(rate, &kind, frequency);
        Self {
            pitch: Pitch::new(rate, 2_f32.powf(HIGH * STRENGTH / 12.0)),
            filters: [
                filter(Kind::High, 60.0 + 260.0 * STRENGTH),
                filter(Kind::Peak(4.0 * STRENGTH), 1300.0),
                filter(Kind::Shelf(12.0 * STRENGTH), 2200.0),
                filter(Kind::Low, 11_000.0 - 3500.0 * STRENGTH),
            ],
            echo: vec![0.0; (rate * 0.002_667) as usize],
            place: 0,
        }
    }

    /// Changes a block in place.
    pub fn apply(&mut self, block: &mut [f32]) {
        for sample in block {
            let dry = self.filters.iter_mut().fold(self.pitch.next(*sample), |sound, filter| filter.next(sound));
            let echo = self.echo[self.place];
            self.echo[self.place] = dry + 0.3 * echo;
            self.place = (self.place + 1) % self.echo.len();
            let sound = (0.75 - 0.1 * STRENGTH) * (dry + RING * STRENGTH * echo);
            *sample = limited(sound);
        }
    }
}

/// Only bends single peaks.
fn limited(sound: f32) -> f32 {
    let level = sound.abs();
    if level <= 0.7 { sound } else { (0.7 + 0.3 * ((level - 0.7) / 0.3).tanh()).copysign(sound) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = 24_000;

    /// A second of a tone.
    fn tone(frequency: f32) -> Vec<f32> {
        (0..RATE).map(|i| 0.4 * (TAU * frequency * i as f32 / RATE as f32).sin()).collect()
    }

    /// How often the sound rises through zero in the second half.
    fn rises(sound: &[f32]) -> usize {
        sound[RATE / 2..].windows(2).filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0).count() * 2
    }

    #[test]
    fn the_voice_becomes_higher_but_not_faster() {
        let mut sound = tone(440.0);
        Robot::new(RATE).apply(&mut sound);
        assert_eq!(sound.len(), RATE);
        let expected = 440.0 * 2_f32.powf(HIGH * STRENGTH / 12.0);
        assert!((rises(&sound) as f32 - expected).abs() < 12.0, "{} instead of {expected}", rises(&sound));
        assert!(sound.iter().all(|sample| sample.is_finite() && sample.abs() <= 1.0));
    }

    #[test]
    fn blocks_leave_no_trace() {
        let (mut whole, mut parts) = (tone(200.0), tone(200.0));
        Robot::new(RATE).apply(&mut whole);
        let mut robot = Robot::new(RATE);
        parts.chunks_mut(777).for_each(|part| robot.apply(part));
        assert_eq!(whole, parts);
    }

    #[test]
    fn filters_do_what_they_are_called() {
        let loudness = |kind: Kind, cut: f32, frequency: f32| {
            let mut filter = Filter::new(RATE as f32, &kind, cut);
            let sound: Vec<_> = tone(frequency).into_iter().map(|sample| filter.next(sample)).collect();
            sound[RATE / 2..].iter().fold(0.0_f32, |most, sample| most.max(sample.abs())) / 0.4
        };
        assert!(loudness(Kind::High, 300.0, 50.0) < 0.05 && loudness(Kind::High, 300.0, 3000.0) > 0.95);
        assert!(loudness(Kind::Low, 3000.0, 11_000.0) < 0.05 && loudness(Kind::Low, 3000.0, 200.0) > 0.95);
        assert!((loudness(Kind::Peak(6.0), 1000.0, 1000.0) - 1.995).abs() < 0.05);
        assert!((loudness(Kind::Shelf(6.0), 1000.0, 9000.0) - 1.995).abs() < 0.05);
    }
}
