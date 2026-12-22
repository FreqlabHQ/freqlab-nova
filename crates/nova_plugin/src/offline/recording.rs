//! The signal recording [`OfflineRunner::render`](super::OfflineRunner::render) makes
//! for the browser mode to replay.

use serde::Serialize;

/// The browser-mode recording format (`@freqlab/nova-core` `Recording`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    /// Always `"nova-recording"`.
    pub format: &'static str,
    /// The format version, 1.
    pub version: u32,
    /// The plugin's ID.
    pub plugin: String,
    /// The render's sample rate in Hz.
    pub sample_rate: f64,
    /// The signals the frames hold.
    pub signals: Vec<RecordedSignal>,
    /// Signal batches, 60 a second of audio.
    pub frames: Vec<RecordedFrame>,
    /// Parameter changes during the render.
    pub params: Vec<RecordedParam>,
    /// The render's length in milliseconds.
    pub duration_ms: f64,
}

/// One signal of a [`Recording`], as plugin.toml declares it.
#[derive(Debug, Clone, Serialize)]
pub struct RecordedSignal {
    /// The signal's key (`output.peak`, say).
    pub key: String,
    /// The ID batches refer to it by.
    pub id: u32,
    /// What it measures.
    pub kind: nova_signal::SignalKind,
    /// Values per update (bins of a spectrum, points of a scope).
    pub size: usize,
}

/// One analysis frame of a [`Recording`].
#[derive(Debug, Clone, Serialize)]
pub struct RecordedFrame {
    /// Milliseconds from the start.
    pub t: f64,
    /// Base64 signal batch.
    pub b: String,
}

/// A parameter change in a [`Recording`].
#[derive(Debug, Clone, Serialize)]
pub struct RecordedParam {
    /// Milliseconds from the start.
    pub t: f64,
    /// The parameter's plugin.toml key.
    pub key: String,
    /// The plain value.
    pub value: f64,
}
