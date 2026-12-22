//! MIDI the runtime handles itself: controllers mapped to parameters, and MIDI-CI.

pub(crate) struct MidiLink {
    /// MIDI controllers mapped to parameters (`[[midi_map]]`, `[midi] learn`).
    pub(crate) map: crate::midi_map::MidiMap,
    /// MIDI-CI answered by Nova (`Dsp::MIDI_CI`), set up at the first activation, when the
    /// host's note dialect is known.
    pub(crate) ci: std::sync::OnceLock<crate::midi_ci::CiShared>,
}

impl MidiLink {
    pub(crate) fn new(info: &crate::PluginInfo) -> Self {
        Self {
            map: crate::midi_map::MidiMap::new(info.midi_map, info.midi_learn),
            ci: std::sync::OnceLock::new(),
        }
    }
}
