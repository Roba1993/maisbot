//! The speech model: Pocket TTS by Kyutai, computed by the `ptts` crate by Gradium.
//!
//! Follows the browser build of `ptts` (`ptts-wasm`, MIT OR Apache-2.0), reduced to what Maisbot
//! needs: one voice, 8 bit weights, one thread.

use std::collections::HashMap;
use std::io::Cursor;

use ptts::flow_lm::{FlowLMState, NormalRng, StepInput};
use ptts::loader::{load_voice_emb_from_bytes, remap_key};
use ptts::mimi::MimiDecoderState;
use ptts::plan::{self, EosPolicy};
use ptts::preprocess::{Normalize, Rules};
use ptts::tok::Tok;
use ptts::transformer::{LayerAttentionState, StreamingMHAState, StreamingTransformerState};
use ptts::tts_model::{MAX_TOKENS_PER_CHUNK, TTSConfig, TTSModel, TTSState};
use xn::nn::VB;
use xn::quantized::Q80F32;
use xn::{CPU, CpuDevice, Tensor, TypedTensor};

use crate::Lang;

/// How freely the voice varies. The value `ptts` uses by default.
const TEMPERATURE: f32 = 0.3;

/// The state of the transformer: what the voice leaves behind and every sentence starts from.
type VoiceState = StreamingTransformerState<f32, CpuDevice>;

/// The model could not be loaded or failed while speaking.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct EngineError(String);

impl From<ptts::Error> for EngineError {
    fn from(error: ptts::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<xn::Error> for EngineError {
    fn from(error: xn::Error) -> Self {
        Self(error.to_string())
    }
}

/// A loaded model with the voice.
pub struct Engine {
    model: TTSModel<Q80F32>,
    voice: VoiceState,
    normalize: Normalize,
    frame_rate: f64,
}

/// A text that is being spoken.
pub struct Generation {
    /// The voice state, with room for the longest chunk.
    base: VoiceState,
    chunks: std::vec::IntoIter<plan::Chunk>,
    current: Option<ChunkState>,
    rng: NormalRng,
}

/// The chunk being generated. `ptts` splits long texts into chunks at sentence ends.
struct ChunkState {
    tts: TTSState<Q80F32>,
    mimi: MimiDecoderState<f32, CpuDevice>,
    /// Hides the decoder's start from a blank state.
    fade: plan::FadeIn,
    latent: Option<Tensor<f32, CpuDevice>>,
    frames_left: usize,
    end: EosPolicy,
}

impl Engine {
    /// Loads a model from the contents of its four files: structure (JSON), weights (GGUF), tokenizer
    /// (JSON) and voice (safetensors).
    pub fn load(lang: Lang, config: &[u8], weights: Vec<u8>, tokenizer: &[u8], voice: &[u8]) -> Result<Self, EngineError> {
        let config: TTSConfig =
            serde_json::from_slice(config).map_err(|error| EngineError(format!("model structure: {error}")))?;
        // German numbers are already written as words, `ptts` would read some of them wrongly.
        let language = match lang {
            Lang::De => "none",
            Lang::En => "en",
            Lang::Fr => "fr",
            Lang::It => "it",
        };
        let normalize = language.parse::<Normalize>()?.with_rules(Rules::DEFAULT);

        let weights = VB::load_gguf_with_key_map(Cursor::new(weights), CPU, remap_key)?;
        let tokenizer = Box::new(Tok::from_bytes(tokenizer)?);
        let model = TTSModel::load(&weights.root(), tokenizer, &config, &HashMap::new())?;
        let voice = load_voice(&model, voice, &config)?;
        Ok(Self { model, voice, normalize, frame_rate: config.mimi.frame_rate })
    }

    /// The sample rate of the sound in Hz.
    pub fn sample_rate(&self) -> usize {
        self.model.sample_rate()
    }

    /// Prepares a text. The same seed gives the same sound.
    pub fn start(&self, text: &str, seed: u64) -> Result<Generation, EngineError> {
        let rng = NormalRng::new(TEMPERATURE, seed)?;
        let Some(tokenizer) = self.model.flow_lm.conditioner.tokenizer.as_deref() else {
            return Err(EngineError("the model has no tokenizer".into()));
        };
        let chunks = plan::chunks(tokenizer, text, self.normalize, MAX_TOKENS_PER_CHUNK, self.frame_rate)?;
        let chunks = plan::fit_or_error(chunks, plan::MAX_FIT_TOKENS, tokenizer, self.frame_rate)?;
        // Room for the voice and the longest chunk with its text and sound.
        let voice = voice_len(&self.voice);
        let budget = chunks.iter().map(|chunk| voice + chunk.tokens.len() + chunk.frame_budget).max().unwrap_or(0);
        Ok(Generation { base: self.voice.with_seq_budget(budget)?, chunks: chunks.into_iter(), current: None, rng })
    }

    /// Computes the next 80 ms of sound, or `None` at the end of the text.
    pub fn step(&self, generation: &mut Generation) -> Result<Option<Vec<f32>>, EngineError> {
        loop {
            if generation.current.is_none() {
                let Some(chunk) = generation.chunks.next() else {
                    return Ok(None);
                };
                generation.current = Some(self.begin(&generation.base, &chunk)?);
            }
            let Generation { current, rng, .. } = &mut *generation;
            if let Some(chunk) = current
                && chunk.frames_left > 0
            {
                return self.frame(chunk, rng).map(Some);
            }
            *current = None;
        }
    }

    /// Gives the model the text of a chunk.
    fn begin(&self, base: &VoiceState, chunk: &plan::Chunk) -> Result<ChunkState, EngineError> {
        let mut tts = TTSState { flow_lm_state: FlowLMState::new(base.clone(), None) };
        self.model.prompt_text_and_bos(&mut tts, &chunk.tokens)?;
        Ok(ChunkState {
            tts,
            mimi: self.model.init_mimi_state(1)?,
            fade: plan::FadeIn::new(self.model.sample_rate()),
            latent: None,
            frames_left: chunk.frame_budget,
            end: EosPolicy::new(chunk.frames_after_eos),
        })
    }

    /// Computes one frame of a chunk.
    fn frame(&self, chunk: &mut ChunkState, rng: &mut NormalRng) -> Result<Vec<f32>, EngineError> {
        let input = match &chunk.latent {
            None => StepInput::Bos { batch: 1 },
            Some(latent) => StepInput::Latent(latent),
        };
        let (latent, end) = self.model.generate_step_parts(&mut chunk.tts, input, rng)?;
        let sound = self.model.decode_latent(&latent, &mut chunk.mimi)?;
        let sound = sound.narrow(0, ..1)?.contiguous()?;
        let mut sound = sound.reshape(sound.elem_count())?.to_vec()?;
        chunk.fade.apply(&mut sound);
        chunk.latent = Some(latent);
        chunk.frames_left -= 1;
        // The frame that ends the chunk still belongs to it.
        if chunk.end.should_stop(self.model.eos_from_logit(&end.to_vec()?)) {
            chunk.frames_left = 0;
        }
        Ok(sound)
    }
}

/// The number of positions a voice occupies. All layers advance together.
fn voice_len(state: &VoiceState) -> usize {
    state
        .layer_states
        .iter()
        .find_map(|layer| match layer {
            LayerAttentionState::FlowLm(attention) => Some(attention.current_end),
            _ => None,
        })
        .unwrap_or(0)
}

/// Loads a voice, either stored as the finished state of the transformer or as an embedding that
/// the model has to process once.
fn load_voice(model: &TTSModel<Q80F32>, bytes: &[u8], config: &TTSConfig) -> Result<VoiceState, EngineError> {
    let name = |layer| format!("transformer.layers.{layer}.self_attn/cache");
    let tensors = xn::safetensors::load_from_buffer(bytes, &CPU)?;
    if !tensors.contains_key(&name(0)) {
        let voice = load_voice_emb_from_bytes(bytes, config.embeddings_ext.as_deref(), model.speaker_proj(), model.device())?;
        let mut state = model.init_flow_lm_state(1, voice.dim(1usize)?)?;
        model.prompt_audio(&mut state, &voice)?;
        return Ok(state.flow_lm_state.transformer_state);
    }
    let mut layer_states = Vec::with_capacity(config.flow_lm.num_layers);
    for layer in 0..config.flow_lm.num_layers {
        let Some(TypedTensor::F32(cache)) = tensors.get(&name(layer)) else {
            return Err(EngineError(format!("the voice lacks layer {layer}")));
        };
        let (two, batch, len, heads, head_dim) = cache.dims5()?;
        if two != 2 {
            return Err(EngineError(format!("the voice's layer {layer} is malformed")));
        }
        let half = |i: usize| -> Result<_, xn::Error> {
            cache.narrow(0, i..i + 1)?.contiguous()?.reshape((batch, len, heads, head_dim))
        };
        layer_states.push(LayerAttentionState::FlowLm(StreamingMHAState {
            k_cache: half(0)?,
            v_cache: half(1)?,
            current_end: len,
            ring: None,
        }));
    }
    Ok(StreamingTransformerState { layer_states })
}
