use std::{
    borrow::Cow,
    error::Error,
    fmt::{Display, Formatter},
};

use super::process_buffer::AudioBufferError;

/// Why a call into the plugin failed. Backends map each to their format's error code.
#[derive(Debug)]
#[non_exhaustive]
pub enum PluginError {
    /// An argument was out of range or named something that doesn't exist.
    InvalidParameter,
    /// The call can't be answered in the plugin's current state, or the data handed over
    /// (a state chunk, audio buffers) was refused.
    InvalidState,
    /// The host drives the editor from a thread model the plugin's GUI can't run under.
    UnsupportedHostGuiThreadingModel,
    /// The call is only allowed while the plugin is inactive.
    RequiresInactive,
    /// Anything else, with text for the log.
    Message(Cow<'static, str>),
}

impl Display for PluginError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidParameter => f.write_str("invalid parameter"),
            Self::InvalidState => f.write_str("invalid state"),
            Self::UnsupportedHostGuiThreadingModel => {
                f.write_str("unsupported host GUI threading model")
            }
            Self::RequiresInactive => f.write_str("operation requires inactive processing state"),
            Self::Message(message) => f.write_str(message),
        }
    }
}

impl Error for PluginError {}

/// The result of a call into the plugin.
pub type PluginResult<T> = Result<T, PluginError>;

impl From<AudioBufferError> for PluginError {
    fn from(_value: AudioBufferError) -> Self {
        Self::InvalidState
    }
}
