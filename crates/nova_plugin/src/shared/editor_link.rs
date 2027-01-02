//! Everything that passes between the editor and the rest of the plugin: its saved
//! state, its messages, notes and MIDI, and where it draws its controls.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use parking_lot::Mutex;

use super::controls::ControlMap;
use super::sysex_queue::SysExQueue;
use crate::events::Event;
use crate::payload::ByteQueue;
use crate::plugin_dsp::Message;

/// Notes from the on-screen keyboard between two blocks: several full chords pressed and
/// released.
const NOTES_CAPACITY: usize = 256;
/// Messages to the DSP between two blocks. The editor sends a handful per frame.
const TO_DSP_CAPACITY: usize = 256;
/// Messages to the editor between two of its updates (about 16 ms): a few per block at
/// the smallest block sizes.
const TO_EDITOR_CAPACITY: usize = 1024;
/// Host MIDI mirrored to a listening editor between two of its updates.
const MIDI_CAPACITY: usize = 512;
/// Bytes of binary messages waiting for the DSP: two full payloads.
const TO_DSP_BYTES: usize = 2 * crate::MAX_PAYLOAD_BYTES;
/// Bytes of binary messages waiting for the editor, which drains once per update while
/// the DSP may answer several requests in one block: four full payloads.
const TO_EDITOR_BYTES: usize = 4 * crate::MAX_PAYLOAD_BYTES;

pub(crate) struct EditorLink {
    /// Persisted editor state (page, camera, keyboard mode...). Saved in the state chunk.
    pub(crate) state: Mutex<serde_json::Value>,
    /// Bumped when restored state replaced the editor state, so an open editor reloads it.
    pub(crate) state_generation: AtomicU32,
    /// Notes the editor played (on-screen keyboard), for the next block.
    pub(crate) notes: nova_sync::SpscRing<Event>,
    /// Messages from the editor to the DSP, and back.
    pub(crate) to_dsp: nova_sync::SpscRing<Message>,
    pub(crate) to_editor: nova_sync::SpscRing<Message>,
    /// Binary messages from the editor to the DSP (requests among them), and from the DSP
    /// to the editor (replies among them).
    pub(crate) to_dsp_bytes: ByteQueue,
    pub(crate) to_editor_bytes: ByteQueue,
    /// Messages from the main-thread side to the editor (main thread only).
    pub(crate) from_main: Mutex<VecDeque<Message>>,
    /// Events from the main-thread side to the editor (`MainContext::emit`), as names and
    /// JSON values (main thread only).
    pub(crate) main_events: Mutex<VecDeque<(String, serde_json::Value)>>,
    /// The host's MIDI as MIDI 1.0 channel messages, for an editor that asked
    /// (`client.onMidi`); dropped when full or nobody listens.
    pub(crate) midi: nova_sync::SpscRing<[u8; 3]>,
    pub(crate) midi_wanted: AtomicBool,
    /// SysEx from the editor for the DSP, and the host's SysEx for a listening editor.
    pub(crate) sysex: SysExQueue,
    pub(crate) host_sysex: SysExQueue,
    /// Where the open editor draws each parameter's control (VST3 `IParameterFinder`).
    pub(crate) controls: ControlMap,
    /// The editor's size as the host last accepted it (set when the editor controller is
    /// made), saved with the session as `editor.nova.window`.
    pub(crate) resize: std::sync::OnceLock<crate::gui::ResizeHandle>,
}

impl EditorLink {
    pub(crate) fn new(info: &crate::PluginInfo) -> Self {
        Self {
            state: Mutex::new(serde_json::Value::Object(Default::default())),
            state_generation: AtomicU32::new(0),
            notes: nova_sync::SpscRing::new(NOTES_CAPACITY),
            to_dsp: nova_sync::SpscRing::new(TO_DSP_CAPACITY),
            to_editor: nova_sync::SpscRing::new(TO_EDITOR_CAPACITY),
            to_dsp_bytes: ByteQueue::new(TO_DSP_BYTES),
            to_editor_bytes: ByteQueue::new(TO_EDITOR_BYTES),
            from_main: Mutex::new(VecDeque::new()),
            main_events: Mutex::new(VecDeque::new()),
            midi: nova_sync::SpscRing::new(MIDI_CAPACITY),
            midi_wanted: AtomicBool::new(false),
            sysex: SysExQueue::new(info.midi_input),
            host_sysex: SysExQueue::new(info.midi_input),
            controls: ControlMap::default(),
            resize: std::sync::OnceLock::new(),
        }
    }

    /// `[audio-thread]` Copies one host event to the editor's MIDI queue, when it listens.
    pub(crate) fn mirror_midi(&self, note: &Event) {
        if self.midi_wanted.load(Ordering::Relaxed) {
            crate::events::to_midi1(note, |data| {
                // Dropped when the editor's queue is full: it is a monitor, not a recorder.
                self.midi.push(data);
            });
        }
    }
}
