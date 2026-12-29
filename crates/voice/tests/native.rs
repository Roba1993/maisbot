//! Speaks a sentence and listens to it, in the way of the native app.
//!
//! Needs the models: `MAISBOT_VOICE_URL=http://host/folder cargo test -p maisbot-voice --all-features --test native -- --ignored`
#![cfg(all(feature = "client", feature = "compute", not(target_arch = "wasm32")))]

use std::{cell::Cell, env, fs, path::PathBuf, rc::Rc};

use futures::{executor::LocalPool, task::LocalSpawnExt};
use maisbot_voice::{
    Lang,
    client::{Ear, EarEvent, Place, Source, Voice, VoiceEvent},
    hearing::Resampler,
    speech::{Blocks, Engine, Robot},
    text::pieces,
};

const TEXT: &str = "Guten Morgen. Bitte öffne die Datei und starte die Tests noch einmal.";

fn place(pool: &LocalPool) -> Place {
    let spawner = pool.spawner();
    Place {
        worker_url: String::new(),
        models_url: env::var("MAISBOT_VOICE_URL").expect("set MAISBOT_VOICE_URL"),
        key: None,
        lang: Lang::De,
        spawn: Rc::new(move |task| spawner.spawn_local(task).expect("the pool runs")),
    }
}

/// The samples of a text at 24 kHz, with the time needed per second of sound.
fn say(folder: &str) -> (Vec<f32>, f64) {
    let data = env::var_os("MAISBOT_VOICE_DATA").map(PathBuf::from);
    let data = data.unwrap_or_else(|| env::home_dir().unwrap().join(".maisbot/voice")).join(folder);
    let file = |name| fs::read(data.join(name)).unwrap();
    let [config, weights, tokenizer, voice] = ["config.json", "model.q8.gguf", "tokenizer.json", "juergen.safetensors"].map(file);
    let engine = Engine::load(Lang::De, &config, weights, &tokenizer, &voice).unwrap();
    let start = std::time::Instant::now();
    let (mut blocks, mut robot, mut sound) = (Blocks::new(engine.sample_rate()), Robot::new(engine.sample_rate()), Vec::new());
    for piece in pieces(TEXT, Lang::De) {
        let mut speech = engine.start(&piece.say, 7).unwrap();
        blocks.begin(piece.lang);
        while let Some(frame) = engine.step(&mut speech).unwrap() {
            sound.extend(blocks.push(&frame).unwrap_or_default());
        }
        sound.extend(blocks.finish(&piece.say).unwrap_or_default());
    }
    robot.apply(&mut sound);
    let seconds = sound.len() as f64 / engine.sample_rate() as f64;
    (sound, start.elapsed().as_secs_f64() / seconds)
}

#[test]
#[ignore = "needs the models"]
fn what_is_said_is_understood() {
    let mut pool = LocalPool::new();
    let voice = Voice::new(place(&pool), |event: VoiceEvent| eprintln!("{event:?}"));
    pool.run_until(voice.load(Lang::De)).unwrap();
    let (sound, share) = say("pocket-de-1");
    eprintln!("{:.1} s of sound, computed in {share:.2} s per second", sound.len() as f64 / 24_000.0);
    assert!(share < 0.8, "too slow to speak: {share}");

    let slowest = Rc::new(Cell::new(0.0_f64));
    let seen = Rc::clone(&slowest);
    let ear = Ear::new(place(&pool), move |event| match event {
        EarEvent::Load { work_ms, sound_ms } => seen.set(seen.get().max(work_ms / sound_ms)),
        EarEvent::Text(text) => eprintln!("{text}"),
        EarEvent::Level { .. } => {}
        other => eprintln!("{other:?}"),
    });
    assert!(pool.run_until(ear.load()).unwrap(), "there is no graphics unit");
    let text = pool.run_until(async {
        ear.start(Source::App).await.unwrap();
        for piece in Resampler::new(24_000.0).push(&sound).chunks(2048) {
            ear.feed(piece);
        }
        ear.stop().await
    });
    eprintln!("understood: {text} (at most {:.2} s per second)", slowest.get());
    for word in ["Guten Morgen", "Datei", "Tests"] {
        assert!(text.contains(word), "{word} is missing in: {text}");
    }
}

/// Can be heard.
#[test]
#[ignore = "needs the models and speakers"]
fn the_voice_plays_and_stops() {
    let mut pool = LocalPool::new();
    let voice = Voice::new(place(&pool), |event| eprintln!("{event:?}"));
    let stats = pool.run_until(voice.speak("Alles bereit.", || {})).unwrap().expect("nothing was said");
    eprintln!("{stats:?}");
    assert!(stats.seconds > 0.5 && stats.gaps == 0);
    let stop = voice.clone();
    let ended = pool.run_until(voice.speak(TEXT, move || stop.stop())).unwrap();
    assert!(ended.is_none() && !voice.is_speaking());
}
