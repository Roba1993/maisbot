//! The microphone.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};

use super::system;
use crate::client::{Place, VoiceError};
use crate::hearing::Resampler;

/// An open microphone. Dropping it closes it.
pub(crate) struct Microphone(#[expect(dead_code, reason = "only has to stay open")] Stream);

impl Microphone {
    /// Passes the sound at 16 kHz to `on_sound`. The operating system asks the user.
    pub(crate) async fn open(place: &Place, on_sound: impl Fn(&[f32]) + 'static) -> Result<Self, VoiceError> {
        let device = cpal::default_host().default_input_device().ok_or(VoiceError::NoMicrophone)?;
        let config = device.default_input_config().map_err(system)?;
        let format = config.sample_format();
        let config = config.config();
        let mut resampler = Resampler::new(config.sample_rate as f32);
        let (send, mut sound) = unbounded::<Vec<f32>>();
        let stream = match format {
            SampleFormat::F32 => listen::<f32>(&device, config, send),
            SampleFormat::I32 => listen::<i32>(&device, config, send),
            SampleFormat::I16 => listen::<i16>(&device, config, send),
            SampleFormat::U16 => listen::<u16>(&device, config, send),
            other => return Err(VoiceError::System(format!("microphones with {other} are not supported"))),
        }?;
        stream.play().map_err(system)?;
        // Ends when the stream is dropped, with the last sound handed over.
        (place.spawn)(Box::pin(async move {
            while let Some(samples) = sound.next().await {
                on_sound(&resampler.push(&samples));
            }
        }));
        Ok(Self(stream))
    }
}

/// Opens the microphone.
fn listen<T: SizedSample>(
    device: &cpal::Device,
    config: StreamConfig,
    send: UnboundedSender<Vec<f32>>,
) -> Result<Stream, VoiceError>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let read = move |sound: &[T], _: &cpal::InputCallbackInfo| {
        let mono = |frame: &[T]| frame.iter().map(|sample| f32::from_sample(*sample)).sum::<f32>() / channels as f32;
        let _ = send.unbounded_send(sound.chunks(channels).map(mono).collect());
    };
    let failed = |error| eprintln!("microphone: {error}");
    device.build_input_stream(&config, read, failed, None).map_err(system)
}
