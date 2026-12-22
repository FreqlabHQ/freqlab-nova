use crate::NotePortInfo;

/// The plugin's note and MIDI ports (VST3 event buses; AU has one MIDI input and output).
pub trait PluginNotePortsExtension: Send + Sync + 'static {
    /// `[realtime-safe & thread-safe]`
    fn note_port_count(&self, is_input: bool) -> u32;

    /// `[non-realtime & thread-safe]`
    fn note_port_info(&self, index: u32, is_input: bool) -> Option<NotePortInfo>;
}
