//! Reads answers aloud and writes down what is said. Both happen on this device; the hub only hands out the models.
use std::rc::Rc;

use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::StreamExt;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_voice::{
    Lang, SpeakStats,
    client::{Ear, EarEvent, Place, Source, Voice, VoiceError, VoiceEvent},
};

use crate::{app::Maisbot, look::scaled, platform};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Loads the model, the first time also from the hub.
    Loading,
    On,
    /// The last sentence is still being recognized.
    Ending,
}

struct Hearing {
    stage: Stage,
    /// What was in the message before.
    before: SharedString,
    /// From 0 to 1.
    volume: f32,
    /// Whether the message goes out with the last words.
    send: bool,
}

enum Event {
    /// The share of the model that is loaded.
    Loaded(f64),
    /// The first sound of a speech with this number.
    Speaking(u32),
    Spoken(u32, Result<Option<SpeakStats>, VoiceError>),
    Listening(Result<(), VoiceError>),
    Volume(f32),
    Text(String),
    Heard(String),
    Lost(VoiceError),
}

#[derive(Default)]
pub struct Speech {
    /// Created when they are needed for the first time.
    parts: Option<Parts>,
    /// Counts speeches, so that the end of an old one is not taken for the end of the current one.
    number: u32,
    /// The entry of the chat that is read.
    reading: Option<(i64, Stage)>,
    hearing: Option<Hearing>,
    loaded: Option<f64>,
}

struct Parts {
    voice: Voice,
    ear: Ear,
    events: UnboundedSender<Event>,
    _task: Task<()>,
}

/// What was said comes behind what was written.
fn joined(before: &str, said: &str) -> String {
    let gap = if before.is_empty() || said.is_empty() || before.ends_with(char::is_whitespace) { "" } else { " " };
    format!("{before}{gap}{said}")
}

impl Speech {
    /// The entry that is read, and whether it can already be heard.
    pub fn reading(&self) -> Option<(i64, bool)> {
        self.reading.map(|(entry, stage)| (entry, stage == Stage::On))
    }

    /// Whether the message goes out as soon as the last words are written down.
    pub fn will_send(&self) -> bool {
        self.hearing.as_ref().is_some_and(|hearing| hearing.send)
    }

    /// Leaves the message in its field after all, because it is on another page now.
    pub fn keep(&mut self) {
        if let Some(hearing) = &mut self.hearing {
            hearing.send = false;
        }
    }

    pub fn is_hearing(&self) -> bool {
        self.hearing.is_some()
    }
}

impl Maisbot {
    fn speech_parts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &Parts {
        let (hub, language) = (self.settings.hub.trim_end_matches('/'), self.language.code());
        let key = (!platform::WEB).then(|| self.settings.key.clone());
        self.speech.parts.get_or_insert_with(|| {
            let executor = cx.foreground_executor().clone();
            let place = Place {
                worker_url: format!("{hub}/voice"),
                models_url: format!("{hub}/voice-models"),
                key,
                lang: Lang::from_code(language).unwrap_or(Lang::En),
                spawn: Rc::new(move |task| executor.spawn(task).detach()),
            };
            let (events, mut incoming) = unbounded();
            let tell = |events: &UnboundedSender<Event>, event| drop(events.unbounded_send(event));
            let (from_voice, from_ear) = (events.clone(), events.clone());
            let voice = Voice::new(place.clone(), move |event| match event {
                VoiceEvent::Progress { loaded, total, .. } => tell(&from_voice, Event::Loaded(loaded / total)),
                VoiceEvent::Note(text) => eprintln!("voice: {text}"),
            });
            let ear = Ear::new(place, move |event| match event {
                EarEvent::Progress { loaded, total } => tell(&from_ear, Event::Loaded(loaded / total)),
                EarEvent::Level { volume, .. } => tell(&from_ear, Event::Volume(volume as f32)),
                EarEvent::Text(text) => tell(&from_ear, Event::Text(text)),
                EarEvent::Failed(error) => tell(&from_ear, Event::Lost(error)),
                EarEvent::Note(text) => eprintln!("ear: {text}"),
                EarEvent::Load { .. } => {}
            });
            let task = cx.spawn_in(window, async move |this, cx| {
                while let Some(event) = incoming.next().await {
                    if this.update_in(cx, |this, window, cx| this.speech_event(event, window, cx)).is_err() {
                        return;
                    }
                }
            });
            Parts { voice, ear, events, _task: task }
        })
    }

    /// Reads an entry of the chat, or stops if it is being read.
    pub fn read_aloud(&mut self, entry: i64, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if self.speech.is_hearing() {
            return;
        }
        if self.speech.reading.is_some_and(|(current, _)| current == entry) {
            return self.stop_reading(cx);
        }
        self.speech.number += 1;
        self.speech.reading = Some((entry, Stage::Loading));
        self.speech.loaded = None;
        self.error = None;
        let number = self.speech.number;
        let parts = self.speech_parts(window, cx);
        let (voice, events) = (parts.voice.clone(), parts.events.clone());
        let speak = async move {
            let begun = || drop(events.unbounded_send(Event::Speaking(number)));
            let result = voice.speak(&text, begun).await;
            events.unbounded_send(Event::Spoken(number, result)).ok();
        };
        cx.foreground_executor().spawn(speak).detach();
        cx.notify();
    }

    pub fn stop_reading(&mut self, cx: &mut Context<Self>) {
        if self.speech.reading.take().is_some() {
            self.speech.loaded = None;
            if let Some(parts) = &self.speech.parts {
                parts.voice.stop();
            }
            cx.notify();
        }
    }

    /// Begins to write down what is said, or ends it.
    fn dictate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_reading(cx);
        self.error = None;
        let before = self.message.read(cx).value();
        let parts = self.speech_parts(window, cx);
        let (ear, events) = (parts.ear.clone(), parts.events.clone());
        let stage = match &self.speech.hearing {
            None => {
                let start = async move { drop(events.unbounded_send(Event::Listening(ear.start(Source::Microphone).await))) };
                cx.foreground_executor().spawn(start).detach();
                Some(Hearing { stage: Stage::Loading, before, volume: 0., send: false })
            }
            Some(hearing) => {
                let running = hearing.stage == Stage::On;
                let stop = async move {
                    let text = ear.stop().await;
                    if running {
                        events.unbounded_send(Event::Heard(text)).ok();
                    }
                };
                cx.foreground_executor().spawn(stop).detach();
                running.then(|| Hearing { stage: Stage::Ending, before: hearing.before.clone(), volume: 0., send: false })
            }
        };
        self.speech.hearing = stage;
        self.speech.loaded = None;
        // The button must not keep the focus, so that Enter sends.
        self.message.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    /// Turns the microphone off to send the message. Returns whether that is possible right now; otherwise it
    /// happens with the last words.
    pub fn end_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.speech.hearing.as_ref().map(|hearing| hearing.stage) {
            None => return true,
            Some(Stage::Loading) => {
                // Nothing was said yet.
                self.dictate(window, cx);
                return true;
            }
            Some(Stage::On) => self.dictate(window, cx),
            Some(Stage::Ending) => {}
        }
        if let Some(hearing) = &mut self.speech.hearing {
            hearing.send = true;
        }
        cx.notify();
        false
    }

    /// The microphone is never on without the button that turns it off.
    fn end_hidden_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = self.speech.hearing.as_ref().is_some_and(|hearing| hearing.stage == Stage::On);
        if on && !self.shows_composer(window) {
            self.dictate(window, cx);
        }
    }

    /// Nothing listens or speaks while the window is hidden. What was said stays in the message.
    #[cfg(target_os = "macos")]
    pub fn hush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_reading(cx);
        if self.speech.hearing.as_ref().is_some_and(|hearing| hearing.stage != Stage::Ending) {
            self.dictate(window, cx);
        }
    }

    /// Ends everything, also the microphone.
    pub fn end_speech(&mut self, cx: &mut Context<Self>) {
        let Some(parts) = std::mem::take(&mut self.speech).parts else { return };
        parts.voice.stop();
        cx.foreground_executor().spawn(async move { drop(parts.ear.stop().await) }).detach();
    }

    fn speech_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let speech = &mut self.speech;
        match event {
            // A download goes on after a stop, but then nobody waits for it.
            Event::Loaded(share) => speech.loaded = (speech.reading.is_some() || speech.hearing.is_some()).then_some(share),
            Event::Speaking(number) => {
                if let Some((_, stage)) = speech.reading.as_mut().filter(|_| number == speech.number) {
                    (*stage, speech.loaded) = (Stage::On, None);
                }
            }
            Event::Spoken(number, result) => {
                if number == speech.number {
                    (speech.reading, speech.loaded) = (None, None);
                    self.speech_failed(result.err());
                }
            }
            Event::Listening(result) => {
                // Without a recording this is the answer to an attempt that was given up.
                let listening = speech.parts.as_ref().is_some_and(|parts| parts.ear.is_listening());
                if let Some(hearing) = speech.hearing.as_mut().filter(|_| listening) {
                    (hearing.stage, speech.loaded) = (Stage::On, None);
                }
                if let Err(error) = result {
                    (speech.hearing, speech.loaded) = (None, None);
                    self.speech_failed(Some(error));
                }
            }
            Event::Volume(volume) => {
                if let Some(hearing) = &mut speech.hearing {
                    hearing.volume = volume;
                }
                // This comes all the time while the microphone is on.
                self.end_hidden_dictation(window, cx);
            }
            Event::Text(text) => self.write_down(&text, window, cx),
            Event::Heard(text) => {
                self.write_down(&text, window, cx);
                let send = self.speech.hearing.take().is_some_and(|hearing| hearing.send);
                self.message.update(cx, |state, cx| state.focus(window, cx));
                if send {
                    self.send_message(window, cx);
                }
            }
            Event::Lost(error) => {
                if matches!(error, VoiceError::Worker(_)) && self.speech.hearing.as_ref().is_some_and(|h| h.stage == Stage::On) {
                    self.dictate(window, cx);
                }
                self.speech_failed(Some(error));
            }
        }
        cx.notify();
    }

    fn write_down(&self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hearing) = self.speech.hearing.as_ref().filter(|_| !text.is_empty()) {
            let text = joined(&hearing.before, text);
            self.message.update(cx, |state, cx| {
                state.set_value("", window, cx);
                // Unlike a new value, this leaves the cursor behind the text.
                state.insert(text, window, cx);
            });
        }
    }

    fn speech_failed(&mut self, error: Option<VoiceError>) {
        let key = match &error {
            None => return,
            Some(VoiceError::SoundBlocked) => "voice_sound_blocked",
            Some(VoiceError::NoSpeaker) => "voice_no_speaker",
            Some(VoiceError::MicrophoneBlocked) => "voice_microphone_blocked",
            Some(VoiceError::NoMicrophone) => "voice_no_microphone",
            Some(VoiceError::NoGraphics) => "voice_no_graphics",
            Some(VoiceError::System(_) | VoiceError::Worker(_) | VoiceError::Model(_)) => "voice_failed",
        };
        let text = self.language.get(key);
        let detail = error.filter(|_| key == "voice_failed").map(|error| format!(": {error}"));
        self.error = Some(format!("{text}{}", detail.unwrap_or_default()).into());
    }

    /// The button beside the one for sending.
    pub fn dictate_button(&self, cx: &mut Context<Self>) -> Button {
        let stage = self.speech.hearing.as_ref().map(|hearing| hearing.stage);
        let (icon, hint) = if stage.is_some() { (IconName::Square, "dictate_stop") } else { (IconName::Mic, "dictate") };
        let button = Button::new("dictate").small().icon(Icon::new(icon)).tooltip(self.language.get(hint));
        let button = if stage == Some(Stage::On) { button.danger() } else { button.ghost() };
        button
            .disabled(stage == Some(Stage::Ending) || (stage.is_none() && self.send.is_none()))
            .on_click(cx.listener(|this, _, window, cx| this.dictate(window, cx)))
    }

    /// What is going on right now, above the buttons.
    pub fn render_speech(&self, cx: &mut Context<Self>) -> Option<Div> {
        let stage = self.speech.hearing.as_ref().map(|hearing| hearing.stage);
        let key = match (self.speech.loaded, stage, self.speech.reading) {
            (Some(_), ..) => "voice_loading",
            (None, Some(Stage::On), _) => "voice_listening",
            (None, Some(Stage::Ending), _) => "voice_ending",
            (None, Some(Stage::Loading), _) | (None, None, Some((_, Stage::Loading))) => "voice_preparing",
            _ => return None,
        };
        let share = self.speech.loaded.map(|share| format!(" {:.0} %", share * 100.));
        let theme = cx.theme();
        let volume = self.speech.hearing.as_ref().filter(|hearing| hearing.stage == Stage::On).map(|hearing| {
            let bar = div().w(scaled(64.)).h(px(4.)).rounded_full().bg(theme.border);
            bar.child(div().h_full().rounded_full().bg(theme.primary).w(relative(hearing.volume.clamp(0., 1.))))
        });
        let text = format!("{}{}", self.language.get(key), share.unwrap_or_default());
        Some(h_flex().gap_2().text_sm().text_color(theme.muted_foreground).child(text).children(volume))
    }
}

#[cfg(test)]
mod tests {
    use super::joined;

    #[test]
    fn said_text_follows_written_text() {
        assert_eq!(joined("", "Hello."), "Hello.");
        assert_eq!(joined("Please", "check this."), "Please check this.");
        assert_eq!(joined("Please\n", "check this."), "Please\ncheck this.");
        assert_eq!(joined("Please", ""), "Please");
    }
}
