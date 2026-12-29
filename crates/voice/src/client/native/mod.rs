//! What the client needs from the operating system.

mod microphone;
mod player;

use std::{thread, time::Duration};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures::channel::oneshot;

pub(crate) use microphone::Microphone;
pub(crate) use player::Player;

use super::VoiceError;
use crate::compute::native::start;
use crate::protocol::{In, Out};

/// The thread that computes. Dropping it ends it.
pub(crate) struct Worker(UnboundedSender<In>);

impl Worker {
    /// Starts a thread. There is no file to load.
    #[expect(clippy::unnecessary_wraps, reason = "browsers can fail here")]
    pub(crate) fn start(_: &str) -> Result<(Self, UnboundedReceiver<Out>), VoiceError> {
        let (to, from) = start();
        Ok((Self(to), from))
    }

    /// Sends a message.
    pub(crate) fn send(&self, message: In) {
        let _ = self.0.unbounded_send(message);
    }
}

/// Waits.
pub(crate) async fn sleep(milliseconds: u32) {
    let (done, waiting) = oneshot::channel::<()>();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(milliseconds.into()));
        drop(done);
    });
    let _ = waiting.await;
}

/// The error of the sound system.
fn system(error: impl std::fmt::Display) -> VoiceError {
    VoiceError::System(error.to_string())
}
