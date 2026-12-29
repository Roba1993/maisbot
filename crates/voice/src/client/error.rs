//! What can go wrong.

/// Why speaking or listening does not work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VoiceError {
    /// The browser only allows sound after a click. Trying again after a click helps.
    #[error("the browser does not allow sound yet")]
    SoundBlocked,
    /// The device has no speakers.
    #[error("there are no speakers")]
    NoSpeaker,
    /// The user or the browser denied the microphone.
    #[error("the microphone is blocked")]
    MicrophoneBlocked,
    /// The device has no microphone.
    #[error("there is no microphone")]
    NoMicrophone,
    /// The recognition needs a graphics unit to keep up.
    #[error("there is no graphics unit")]
    NoGraphics,
    /// The browser or the operating system lacks something.
    #[error("the system refused: {0}")]
    System(String),
    /// The worker could not be started or broke down. The next attempt starts a new one.
    #[error("the voice worker failed: {0}")]
    Worker(String),
    /// A model could not be loaded or failed.
    #[error("{0}")]
    Model(String),
}
