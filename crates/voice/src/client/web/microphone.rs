//! The microphone.

use js_sys::Float32Array;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AudioContext, AudioContextOptions, AudioWorkletNode, AudioWorkletNodeOptions, DomException, MediaStream,
    MediaStreamConstraints, MediaStreamTrack, MediaTrackConstraints, MessageEvent,
};

use crate::client::{Place, VoiceError};
use crate::hearing::{RATE, Resampler};

/// An open microphone. Dropping it closes it.
pub(crate) struct Microphone {
    _stream: Stream,
    _context: Context,
    _on_sound: Closure<dyn FnMut(MessageEvent)>,
}

/// The stream of the microphone, ended when dropped.
struct Stream(MediaStream);

impl Drop for Stream {
    fn drop(&mut self) {
        for track in self.0.get_tracks() {
            track.unchecked_into::<MediaStreamTrack>().stop();
        }
    }
}

/// An audio context, closed when dropped.
struct Context(AudioContext);

impl Drop for Context {
    fn drop(&mut self) {
        let _ = self.0.close();
    }
}

impl Microphone {
    /// Asks for the microphone and passes its sound at 16 kHz to `on_sound`.
    pub(crate) async fn open(place: &Place, on_sound: impl Fn(&[f32]) + 'static) -> Result<Self, VoiceError> {
        let stream = Stream(ask().await?);
        // Hands on the sound as mono.
        let script = format!("{}/microphone.js", place.worker_url.trim_end_matches('/'));
        let options = AudioContextOptions::new();
        options.set_sample_rate(RATE as f32);
        let wanted = AudioContext::new_with_context_options(&options);
        let (context, node) = match connect(wanted, &stream, &script).await {
            Ok(connected) => connected,
            // Firefox insists on the rate of the microphone.
            Err(_) => connect(AudioContext::new(), &stream, &script).await?,
        };
        let mut resampler = Resampler::new(context.0.sample_rate());
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let samples: Float32Array = event.data().unchecked_into();
            on_sound(&resampler.push(&samples.to_vec()));
        });
        let port = node.port()?;
        port.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        Ok(Self { _stream: stream, _context: context, _on_sound: on_message })
    }
}

/// Asks the user for the microphone.
async fn ask() -> Result<MediaStream, VoiceError> {
    let window = web_sys::window().ok_or_else(|| VoiceError::System("no window".into()))?;
    // Missing without HTTPS, which the generated binding does not expect.
    let devices = js_sys::Reflect::get(&window.navigator(), &"mediaDevices".into())?;
    let devices: web_sys::MediaDevices =
        devices.dyn_into().map_err(|_| VoiceError::System("the microphone needs HTTPS".into()))?;
    let sound = MediaTrackConstraints::new();
    sound.set_echo_cancellation(&true.into());
    sound.set_noise_suppression(&true.into());
    sound.set_auto_gain_control(&true.into());
    let constraints = MediaStreamConstraints::new();
    constraints.set_audio(&sound);
    let stream = JsFuture::from(devices.get_user_media_with_constraints(&constraints)?).await;
    match stream {
        Ok(stream) => Ok(stream.unchecked_into()),
        Err(error) => Err(match error.dyn_ref::<DomException>().map(DomException::name) {
            Some(name) if name == "NotAllowedError" => VoiceError::MicrophoneBlocked,
            Some(name) if name == "NotFoundError" => VoiceError::NoMicrophone,
            _ => error.into(),
        }),
    }
}

/// Connects the microphone with an audio context.
async fn connect(
    context: Result<AudioContext, JsValue>,
    stream: &Stream,
    script: &str,
) -> Result<(Context, AudioWorkletNode), JsValue> {
    let context = Context(context?);
    JsFuture::from(context.0.audio_worklet()?.add_module(script)?).await?;
    let options = AudioWorkletNodeOptions::new();
    options.set_number_of_outputs(0);
    let node = AudioWorkletNode::new_with_options(&context.0, "mic", &options)?;
    let source = context.0.create_media_stream_source(&stream.0)?;
    source.connect_with_audio_node(&node)?;
    JsFuture::from(context.0.resume()?).await?;
    Ok((context, node))
}
