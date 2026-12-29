//! Loads models and speaks texts.

use std::rc::Rc;

use super::State;
use super::platform::{self, Pause, VOICE, now, post, post_sound, random};
use crate::Lang;
use crate::protocol::{FromWorker, Model};
use crate::speech::{Blocks, Engine, Robot};
use crate::text::pieces;

/// The model of a language, loaded on first use.
pub(super) async fn engine(state: &State, lang: Lang) -> Result<Rc<Engine>, String> {
    let slot = Rc::clone(state.engines.borrow_mut().entry(lang).or_default());
    let mut slot = slot.lock().await;
    if let Some(engine) = slot.as_ref() {
        return Ok(Rc::clone(engine));
    }
    let folder = format!("pocket-{}-1", lang.code());
    let names = ["config.json", "model.q8.gguf", "tokenizer.json", "juergen.safetensors"];
    let names = names.map(|name| format!("{folder}/{name}"));
    let source = state.source.borrow().clone();
    let files = platform::load(VOICE, Model::Voice(lang), &source, &names).await?;
    let [config, weights, tokenizer, voice] = files;
    let config = platform::bytes(&config).await?;
    let (tokenizer, voice) = (platform::bytes(&tokenizer).await?, platform::bytes(&voice).await?);
    let weights = platform::bytes(&weights).await?;
    let engine = Engine::load(lang, &config, weights, &tokenizer, &voice).map(Rc::new).map_err(|error| error.to_string())?;
    *slot = Some(Rc::clone(&engine));
    Ok(engine)
}

/// Speaks a Markdown answer to a user with the language `home`. Returns early if another speech
/// or a stop comes in between.
pub(super) async fn speak(state: &State, id: u32, markdown: &str, home: Lang) -> Result<(), String> {
    let turn = state.turn.get();
    let pieces = pieces(markdown, home);
    // Load everything first, a change of language must not cause a gap.
    let mut script = Vec::with_capacity(pieces.len());
    for piece in pieces {
        script.push((engine(state, piece.lang).await?, piece));
    }
    if state.turn.get() != turn || script.is_empty() {
        return Ok(());
    }
    post(&FromWorker::Speaking { id, langs: script.iter().map(|(_, piece)| piece.lang).collect() });

    let pause = Pause::new()?;
    let rate = script[0].0.sample_rate();
    let (mut blocks, mut robot) = (Blocks::new(rate), Robot::new(rate));
    let mut start = now();
    let mut send = |block: Option<Vec<f32>>| {
        if let Some(mut block) = block {
            robot.apply(&mut block);
            post_sound(id, now() - start, &block);
            start = now();
        }
    };
    for (engine, piece) in &script {
        let seed = random();
        let mut speech = engine.start(&piece.say, seed).map_err(|error| error.to_string())?;
        blocks.begin(piece.lang);
        while let Some(frame) = engine.step(&mut speech).map_err(|error| error.to_string())? {
            send(blocks.push(&frame));
            // Lets a stop message through.
            pause.wait().await;
            if state.turn.get() != turn {
                return Ok(());
            }
        }
        send(blocks.finish(&piece.say));
    }
    Ok(())
}
