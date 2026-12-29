//! the voice, as an app uses it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::StreamExt;
use futures::channel::oneshot;
use futures::future::{Either, select};

use super::connection::{Connection, Notice, Reply};
use super::platform::{Player, sleep};
use super::{Place, VoiceError};
use crate::protocol::{Model, ToWorker};
use crate::{Lang, SpeakStats};

/// Something the app may want to show.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    /// Bytes downloaded so far for a language. Only the first time, later the browser has them.
    Progress { lang: Lang, loaded: f64, total: f64 },
    /// A remark for the log.
    Note(String),
}

/// the voice. Cloning gives another handle to the same voice.
///
/// Nothing is started or downloaded before the first use.
#[derive(Clone)]
pub struct Voice(Rc<Inner>);

/// What all handles share.
struct Inner {
    place: Place,
    listener: Rc<dyn Fn(VoiceEvent)>,
    connection: RefCell<Option<Rc<Connection>>>,
    player: RefCell<Option<Rc<Player>>>,
    /// Ends the current speech when dropped, together with its number.
    current: RefCell<Option<(u32, oneshot::Sender<()>)>>,
    next: Cell<u32>,
}

impl Voice {
    /// Creates the voice. `listener` receives progress and remarks.
    pub fn new(place: Place, listener: impl Fn(VoiceEvent) + 'static) -> Self {
        Self(Rc::new(Inner {
            place,
            listener: Rc::new(listener),
            connection: RefCell::default(),
            player: RefCell::default(),
            current: RefCell::default(),
            next: Cell::new(0),
        }))
    }

    /// Loads the model of a language in advance. [`Self::speak`] does this itself when needed.
    pub async fn load(&self, lang: Lang) -> Result<(), VoiceError> {
        let connection = self.connection()?;
        let mut replies = connection.request(|id| ToWorker::LoadVoice { id, lang });
        while let Some(reply) = replies.next().await {
            match reply {
                Reply::Done => return Ok(()),
                Reply::Failed(error) => return Err(error),
                _ => {}
            }
        }
        Err(VoiceError::Worker("it stopped answering".into()))
    }

    /// Reads a Markdown answer aloud and waits for the last sound. Has to follow a click.
    ///
    /// Ends any earlier speech. `on_start` is called with the first sound. Returns `None` if the
    /// speech was stopped or the text contains nothing to say.
    pub async fn speak(&self, markdown: &str, on_start: impl FnOnce()) -> Result<Option<SpeakStats>, VoiceError> {
        self.stop();
        let player = self.player()?;
        // Before the first wait, while the click still counts.
        player.wake();
        let connection = self.connection()?;

        let turn = self.0.next.get().wrapping_add(1);
        self.0.next.set(turn);
        let (sender, stopped) = oneshot::channel();
        *self.0.current.borrow_mut() = Some((turn, sender));

        let home = self.0.place.lang;
        let speech = Box::pin(speak(&player, &connection, markdown, home, on_start));
        let result = match select(speech, stopped).await {
            Either::Left((result, _)) => result,
            Either::Right(_) => Ok(None),
        };
        let mine = matches!(&*self.0.current.borrow(), Some((number, _)) if *number == turn);
        if mine {
            self.0.current.take();
            if result.is_err() {
                connection.send(ToWorker::Stop);
            }
        }
        result
    }

    /// Stops reading aloud at once.
    pub fn stop(&self) {
        if self.0.current.take().is_none() {
            return;
        }
        if let Some(connection) = &*self.0.connection.borrow() {
            connection.send(ToWorker::Stop);
        }
    }

    /// Whether the voice is speaking or preparing to.
    pub fn is_speaking(&self) -> bool {
        self.0.current.borrow().is_some()
    }

    /// The worker, started on first use and after a breakdown.
    fn connection(&self) -> Result<Rc<Connection>, VoiceError> {
        let mut slot = self.0.connection.borrow_mut();
        if let Some(connection) = slot.as_ref().filter(|c| !c.is_broken()) {
            return Ok(Rc::clone(connection));
        }
        let listener = Rc::clone(&self.0.listener);
        let notify = move |notice| match notice {
            Notice::Progress { model: Model::Voice(lang), loaded, total } => {
                listener(VoiceEvent::Progress { lang, loaded, total })
            }
            Notice::Progress { .. } => {}
            Notice::Note(text) => listener(VoiceEvent::Note(text)),
        };
        let connection = Connection::start(&self.0.place, Rc::new(notify))?;
        *slot = Some(Rc::clone(&connection));
        Ok(connection)
    }

    /// The player, created on first use.
    fn player(&self) -> Result<Rc<Player>, VoiceError> {
        let mut slot = self.0.player.borrow_mut();
        if let Some(player) = slot.as_ref() {
            return Ok(Rc::clone(player));
        }
        let player = Rc::new(Player::new()?);
        *slot = Some(Rc::clone(&player));
        Ok(player)
    }
}

/// The time in milliseconds.
fn now() -> f64 {
    #[cfg(target_arch = "wasm32")]
    return js_sys::Date::now();
    #[cfg(not(target_arch = "wasm32"))]
    crate::compute::native::now()
}

/// Speaks a text to its end.
async fn speak(
    player: &Player,
    connection: &Connection,
    markdown: &str,
    home: Lang,
    on_start: impl FnOnce(),
) -> Result<Option<SpeakStats>, VoiceError> {
    let begun = now();
    let mut ready = begun;
    let mut on_start = Some(on_start);
    let mut stats = SpeakStats::default();
    player.ready().await?;
    let mut track = player.track()?;
    let mut replies = connection.request(|id| ToWorker::Speak { id, text: markdown.to_owned(), home });
    loop {
        match replies.next().await {
            Some(Reply::Speaking(langs)) => {
                stats.langs = langs;
                ready = now();
                stats.load_ms = ready - begun;
            }
            Some(Reply::Sound(sound, work_ms)) => {
                track.push(&sound)?;
                stats.work_ms += work_ms;
                if let Some(on_start) = on_start.take() {
                    stats.first_ms = now() - ready;
                    on_start();
                }
            }
            Some(Reply::Done) => break,
            Some(Reply::Failed(error)) => return Err(error),
            Some(_) => {}
            None => return Err(VoiceError::Worker("it stopped answering".into())),
        }
    }
    if on_start.is_some() {
        return Ok(None);
    }
    stats.gaps = track.gaps();
    sleep(track.remaining()).await;
    stats.seconds = track.seconds;
    Ok(Some(stats))
}
