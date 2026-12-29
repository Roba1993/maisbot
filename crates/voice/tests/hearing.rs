//! Compares the sound processing with the earlier JavaScript version.
#![cfg(feature = "engine")]

use maisbot_voice::hearing::{MelStream, Resampler, SegmentEvent, Segmenter};

/// The expected values, computed by the JavaScript version from [`sound`].
#[derive(serde::Deserialize)]
struct Expected {
    /// Every ninth frame of one second.
    mels: Vec<Vec<f32>>,
    resampled: Vec<f32>,
    /// Kind, number of samples and sum of their absolute values.
    events: Vec<(String, usize, f64)>,
}

fn expected() -> Expected {
    serde_json::from_str(include_str!("data/hearing.json")).unwrap()
}

/// Noise of changing volume with pauses.
fn sound(rate: usize, seconds: f64) -> Vec<f32> {
    const LOUD: [f64; 10] = [0.0, 0.3, 0.0, 0.3, 0.02, 0.3, 0.0, 0.0, 0.3, 0.0];
    let mut seed = 1_u32;
    (0..(rate as f64 * seconds) as usize)
        .map(|i| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let noise = f64::from(seed >> 16) / 32_768.0 - 1.0;
            let time = i as f64 / rate as f64;
            let loud = LOUD[(time * 2.0) as usize % 10];
            (noise * 0.002 + loud * noise * ((time * 7.0) % 1.0)) as f32
        })
        .collect()
}

#[test]
fn features_are_as_before() {
    let mut frames = Vec::new();
    let mut stream = MelStream::default();
    for piece in sound(16_000, 1.0).chunks(333) {
        stream.push(piece, &mut frames);
    }
    let expected = expected().mels;
    assert_eq!(frames.iter().step_by(9).count(), expected.len());
    for (frame, expected) in frames.iter().step_by(9).zip(expected) {
        for (value, expected) in frame.iter().zip(expected) {
            assert!((value - expected).abs() < 2e-5, "{value} instead of {expected}");
        }
    }
}

#[test]
fn sound_is_converted_as_before() {
    let mut resampler = Resampler::new(44_100.0);
    let pieces = sound(44_100, 0.1);
    let converted: Vec<f32> = pieces.chunks(700).flat_map(|p| resampler.push(p)).collect();
    let expected = expected().resampled;
    assert_eq!(converted.len(), expected.len());
    for (value, expected) in converted.iter().zip(expected) {
        assert!((value - expected).abs() < 1e-6, "{value} instead of {expected}");
    }
}

#[test]
fn sentences_are_cut_as_before() {
    let mut segmenter = Segmenter::default();
    let sound = sound(16_000, 12.0);
    let mut events: Vec<_> = sound.chunks(700).flat_map(|p| segmenter.push(p)).collect();
    events.extend(segmenter.finish());
    let expected = expected().events;
    assert_eq!(events.len(), expected.len());
    for (event, (kind, len, sum)) in events.iter().zip(expected) {
        match event {
            SegmentEvent::Start => assert_eq!(kind, "start"),
            SegmentEvent::End => assert_eq!(kind, "end"),
            SegmentEvent::Sound(samples) => {
                assert_eq!((kind.as_str(), samples.len()), ("sound", len));
                let actual: f64 = samples.iter().map(|s| f64::from(s.abs())).sum();
                assert!((actual - sum).abs() < 1e-2, "{actual} instead of {sum}");
            }
        }
    }
}
