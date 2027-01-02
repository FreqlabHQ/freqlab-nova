//! Warnings for plugin shapes that Logic Pro and GarageBand handle in ways the AU format
//! doesn't say: undocumented host limits, reported by developers, that no build setting
//! can change.

use crate::console::print_warning;
use crate::metadata::{PluginMetadata, PluginProductMetadata};

/// Prints [`logic_limits`] for an AU build.
pub(crate) fn warn_logic_limits(metadata: &PluginMetadata) {
    for warning in logic_limits(metadata) {
        print_warning(&warning);
    }
}

/// What Logic and GarageBand will do differently from what plugin.toml declares, one
/// warning per plugin and limit.
pub(crate) fn logic_limits(metadata: &PluginMetadata) -> Vec<String> {
    metadata.plugins.iter().flat_map(plugin_limits).collect()
}

fn plugin_limits(plugin: &PluginProductMetadata) -> Vec<String> {
    let name = &plugin.plugin_name;
    let mut warnings = Vec::new();
    // Only plugins in a MIDI FX slot (`aumi`) send MIDI on in Logic.
    if plugin.auv2_type == "aumu" && plugin.midi_output {
        warnings.push(format!(
            "{name}: Logic and GarageBand drop the MIDI an instrument sends ([midi] output); \
             only note effects in a MIDI FX slot pass it on. Ship a `kind = \"note-effect\"` \
             plugin for the MIDI part"
        ));
    }
    // An effect with a note input sits in the instrument slot, and its main input comes
    // from the side-chain menu, which offers mono and stereo only.
    let widths: Vec<u32> = plugin.au_channels.iter().map(|(input, _)| *input).collect();
    if plugin.auv2_type == "aumf" && !widths.is_empty() && widths.iter().all(|&input| input > 2) {
        warnings.push(format!(
            "{name}: Logic loads an effect with a note input in the instrument slot and feeds \
             its main input from the side-chain menu, mono or stereo only; this plugin's main \
             input takes only {} channels. Add a mono or stereo configuration to [audio]",
            widths
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(" or ")
        ));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(kind: &str, midi_output: bool, au_channels: &[(u32, u32)]) -> PluginMetadata {
        let mut metadata = crate::metadata::tests::metadata();
        let plugin = &mut metadata.plugins[0];
        plugin.auv2_type = kind.into();
        plugin.midi_output = midi_output;
        plugin.au_channels = au_channels.to_vec();
        metadata
    }

    #[test]
    fn an_instrument_that_sends_midi_is_warned_about() {
        let warnings = logic_limits(&with("aumu", true, &[(0, 2)]));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("drop the MIDI"), "{}", warnings[0]);
        // A note effect, or an instrument without a MIDI output, is fine.
        assert!(logic_limits(&with("aumi", true, &[(0, 0)])).is_empty());
        assert!(logic_limits(&with("aumu", false, &[(0, 2)])).is_empty());
    }

    #[test]
    fn an_effect_with_a_note_input_needs_a_mono_or_stereo_main_input() {
        let warnings = logic_limits(&with("aumf", false, &[(6, 6), (8, 8)]));
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("takes only 6 or 8 channels"),
            "{}",
            warnings[0]
        );
        assert!(logic_limits(&with("aumf", false, &[(6, 6), (2, 2)])).is_empty());
        assert!(logic_limits(&with("aumf", false, &[(1, 1)])).is_empty());
        // Unknown widths, or a plain effect, say nothing.
        assert!(logic_limits(&with("aumf", false, &[])).is_empty());
        assert!(logic_limits(&with("aufx", false, &[(6, 6)])).is_empty());
    }
}
