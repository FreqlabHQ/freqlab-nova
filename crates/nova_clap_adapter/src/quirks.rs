//! Host and wrapper behaviours the CLAP backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. Code that works around a host goes through an entry here rather than checking
//! for the host itself.
//!
//! Entries that decide something are the functions below. Entries the backend applies to
//! every host by the way it is built have no decision to make: they are listed here, and
//! the code they shape names its entry in a comment.
//!
//! "The vendored wrapper" is clap-wrapper v0.18.0 with Nova's patches, under
//! `vendor/clap_wrapper_builder/clap-wrapper` (upstream:
//! <https://github.com/free-audio/clap-wrapper>); paths in a source line are relative to it.
//! Each entry's test drives the callback a host would call, in `abi::tests` unless said
//! otherwise; the tests in this module only pin the edges of the deciding functions.
//!
//! The refusal of a host's content scale on macOS is shared with the other backends:
//! `nova_format_runtime::host_scale_is_refused`, held here by
//! `abi::tests::a_host_scale_is_refused_where_sizes_are_logical`.
//!
//! # Applied to every host
//!
//! **Bitwig Studio rejects the whole GUI extension when its floating-window callbacks are
//! null** (Bitwig 5.2.7), before it asks whether embedding is supported. `set_transient`,
//! `suggest_title`, `show` and `hide` are always present in the vtable; a plugin without a
//! floating editor answers them false, and `is_api_supported` still says no floating API.
//!
//! Source: seen in Bitwig Studio 5.2.7 (the editor never opened with the four callbacks
//! null); no public report is known. CLAP itself lets an embedded-only plugin answer them
//! false (<https://github.com/free-audio/clap/blob/main/include/clap/ext/gui.h>). Remove
//! once Bitwig queries `is_api_supported` first. Test:
//! `abi::tests::the_gui_vtable_keeps_its_floating_callbacks`.
//!
//! **The AAX wrapper calls `latency.get` without checking that the plugin has the
//! extension**, during activation. `get_extension` hands out the latency vtable for every
//! initialised plugin, and it answers zero for one whose core provides no latency
//! (`plugin.init` asserts the extension in debug builds, and warns once in release).
//!
//! Source: the wrapper's AAX activation as first vendored (`_ext._latency->get`). The
//! vendored copy now checks the pointer (`src/detail/aax/wrapper.cpp`,
//! `ClapAsAAX::publishLatency`), so the entry can go once an AAX wrapper build of a plugin
//! without latency has been run in Pro Tools. Test:
//! `abi::tests::latency_is_offered_and_answers_zero_without_a_latency_extension`.
//!
//! **Format wrappers don't pair `start_processing` and `stop_processing` with the
//! format's own activation** (VST3 `setProcessing` and AU render calls arrive on their own
//! schedule, and some hosts skip them). A flag set by those two callbacks would stop audio
//! whenever a host left one out, so the backend keeps none: whether `process` runs is
//! decided by an active processor existing, and `start_processing` answers exactly that.
//!
//! Source: the vendored wrapper's `ClapAsVst3::setProcessing` (`src/wrapasvst3.cpp`) and
//! `WrapAsAUV2::Render` (`src/wrapasauv2.cpp`). Stays: the processor's presence is the
//! truth in every host. Test:
//! `abi::tests::processing_follows_the_processor_not_start_and_stop`.
//!
//! **Format wrappers ask for extensions while they build their native object, before
//! `plugin.init`.** `get_extension` answers null until the capabilities are frozen (without
//! blocking, so the wrapper's constructor never waits on Nova), except for the AU host
//! identifier, which the AU wrapper reports at exactly that moment.
//!
//! Source: the vendored wrapper's AUv2 and VST3 constructors (`src/wrapasauv2.cpp`,
//! `src/wrapasvst3.cpp`). Stays: CLAP forbids the early query
//! (<https://github.com/free-audio/clap/blob/main/include/clap/plugin.h>, `get_extension`),
//! and null is the safe answer to it. Test:
//! `abi::tests::extensions_are_withheld_until_init`.
//!
//! **Format wrappers call `[main-thread]` parameter and port queries from other threads**
//! (the AU wrapper from its render path, the VST3 wrapper from the host's worker threads).
//! Those queries read the capabilities frozen at `plugin.init` and take no lock, so they
//! answer correctly wherever they are called. The ones seen on render paths (port counts
//! and infos, parameter counts and values) log through the real-time logger.
//!
//! Source: the vendored wrapper's `src/detail/auv2/auv2_base_classes.h` and
//! `src/wrapasvst3.cpp`. Stays: lock-free queries cost nothing in hosts that follow the
//! annotations. Test: `abi::tests::parameter_queries_answer_while_the_core_is_locked`.

use clap_sys::id::CLAP_INVALID_ID;
use nova_host_context::LoadedFormat;
use nova_plugin_api::{NoteDialects, NotePortInfo, PARAM_ID_MASK, TransportEvent};

/// **clap-validator asks for output note ports as inputs** (clap-validator 0.3.2): it
/// calls `note_ports.get(index, is_input = true)` for the plugin's output ports and fails
/// the plugin when the call answers false. For that host alone, an input index the plugin
/// doesn't have is answered with the output port at that index. Real hosts keep the false
/// CLAP asks for.
///
/// The host is told apart by name because the call can't be: a real host passing a bad
/// input index makes exactly the same one. The name is the one the validator gives in
/// `clap_host.name`, or its process name when the plugin runs in its own scan process.
///
/// Source: observed with clap-validator 0.3.2
/// (<https://github.com/free-audio/clap-validator/releases/tag/0.3.2>); later releases were
/// not checked. Remove once the validator release Nova pins queries outputs with
/// `is_input = false`. Test:
/// `abi::tests::only_the_validator_is_given_an_output_note_port_for_a_missing_input`.
pub(crate) fn answers_missing_input_note_port_with_output(
    clap_host_name: Option<&str>,
    process_name: &str,
) -> bool {
    const VALIDATOR: &str = "clap-validator";
    clap_host_name.is_some_and(|name| name.contains(VALIDATOR)) || process_name.contains(VALIDATOR)
}

/// **The VST3 wrapper masks a parameter ID's top bit** (VST3 reserves IDs from
/// `0x8000_0000` for the host), so two CLAP parameters that differ only there become one
/// VST3 parameter and their automation lanes cross. A parameter with such an ID is refused
/// at discovery when the plugin runs as VST3, and CLAP's invalid ID is refused in every
/// format.
///
/// Source: VST3's parameter documentation, which keeps IDs above 2147483647 for the host
/// (<https://steinbergmedia.github.io/vst3_dev_portal/pages/Technical+Documentation/Parameters+Automation/Index.html>),
/// and the vendored wrapper's ID translation (`src/detail/vst3/parameter.cpp`). Stays: the
/// range is the format's. Test:
/// `abi::tests::a_parameter_id_vst3_reserves_is_withheld_from_the_vst3_wrapper_alone`.
pub(crate) fn param_id_is_exposable(param_id: u32, plugin_format: LoadedFormat) -> bool {
    param_id != CLAP_INVALID_ID
        && (plugin_format != LoadedFormat::Vst3 || param_id <= PARAM_ID_MASK)
}

/// **The VST3 wrapper makes controller proxy parameters for every MIDI channel a note port
/// reports**, and falls back to sixteen channels when the plugin reports none: about 130
/// hidden parameters per channel, which stalled the VST3 validator on Windows. CLAP note
/// ports carry no channel count, so the backend answers the wrapper with the port's own
/// `midi_channels` (plugin.toml `[midi] channels`, 1 unless the plugin asks for more; all
/// sixteen for an MPE port), the number Nova's native VST3 build gives its event bus.
///
/// What a plugin that keeps the default of 1 loses: `IMidiMapping` covers channel 1 only,
/// so controllers on channels 2 to 16 are not mapped to parameters. Notes and note
/// expressions are unaffected.
///
/// Source: the vendored wrapper's `clap_plugin_as_vst3::getNumMIDIChannels`
/// (`include/clapwrapper/vst3.h`) and its caller `ClapAsVst3::addMIDIBusFrom`
/// (`src/wrapasvst3.cpp`). Stays while the wrapper build exists. Test:
/// `abi::tests::the_vst3_wrapper_is_told_each_note_ports_own_midi_channels`.
pub(crate) fn vst3_midi_channels(port: Option<&NotePortInfo>) -> u32 {
    port.map_or(1, |port| {
        // An MPE port has all sixteen, as the native VST3 build gives it: VST3 can't declare
        // MPE, so a host in MPE mode sends each note's bend, slide and pressure on its member
        // channel, through that channel's controller proxies.
        if port.supported_dialects.contains(NoteDialects::MIDI_MPE) {
            16
        } else {
            u32::from(port.midi_channels.clamp(1, 16))
        }
    })
}

/// **The VST3 and AU wrappers give a loop in beats only, under a seconds timeline flag.**
/// They always set `CLAP_TRANSPORT_HAS_SECONDS_TIMELINE` (for the song position) and fill
/// `loop_start_beats` and `loop_end_beats` from the host's cycle, leaving the seconds loop
/// at 0 s to 0 s. A plugin reading the seconds loop would see an empty one at the start of
/// the song. The backend fills the seconds loop from the beats loop at the event's tempo,
/// which is what the wrapped host's cycle amounts to.
///
/// The shape decides, not the format: an active loop that is a range in beats and empty in
/// seconds, on a transport that claims both timelines, is not something a host means. With
/// no usable tempo there is nothing to convert by, and the event is left as it came. The
/// conversion uses the tempo at the event, as if it held across the loop: right for a
/// constant tempo, an approximation under a tempo map, which the wrapper doesn't pass on.
///
/// Source: <https://github.com/free-audio/clap-wrapper/issues/626>; the vendored wrapper's
/// `src/detail/vst3/process.cpp` and `src/detail/auv2/process.cpp`. Remove once the
/// vendored wrapper fills `loop_start_seconds` and `loop_end_seconds`. Test:
/// `abi::events::tests::a_wrapper_loop_given_only_in_beats_is_filled_in_seconds`.
pub(crate) fn fill_seconds_loop_given_only_in_beats(event: &mut TransportEvent) {
    let flags = event.flags;
    let claims_both_loops =
        flags.is_loop_active() && flags.has_beats_timeline() && flags.has_seconds_timeline();
    let beats_only = event.loop_end_beats > event.loop_start_beats
        && event.loop_end_seconds <= event.loop_start_seconds;
    if claims_both_loops && beats_only && flags.has_tempo() && event.tempo > 0.0 {
        let seconds_per_beat = 60.0 / event.tempo;
        event.loop_start_seconds = event.loop_start_beats * seconds_per_beat;
        event.loop_end_seconds = event.loop_end_beats * seconds_per_beat;
    }
}

#[cfg(test)]
mod tests {
    use nova_plugin_api::TransportFlags;

    use super::*;

    #[test]
    fn only_an_empty_seconds_loop_beside_a_beats_loop_is_filled() {
        let wrapper = TransportEvent {
            flags: TransportFlags::HAS_TEMPO
                | TransportFlags::HAS_BEATS_TIMELINE
                | TransportFlags::HAS_SECONDS_TIMELINE
                | TransportFlags::IS_LOOP_ACTIVE,
            tempo: 120.0,
            loop_start_beats: 8.0,
            loop_end_beats: 16.0,
            ..TransportEvent::default()
        };
        let seconds_loop = |mut event: TransportEvent| {
            fill_seconds_loop_given_only_in_beats(&mut event);
            (event.loop_start_seconds, event.loop_end_seconds)
        };
        assert_eq!(seconds_loop(wrapper), (4.0, 8.0));
        // A seconds loop the host did give is kept, whatever the beats say.
        let given = TransportEvent {
            loop_start_seconds: 1.0,
            loop_end_seconds: 3.0,
            ..wrapper
        };
        assert_eq!(seconds_loop(given), (1.0, 3.0));
        // A loop that is empty in beats too is the host's own.
        let empty = TransportEvent {
            loop_start_beats: 4.0,
            loop_end_beats: 4.0,
            loop_start_seconds: 2.0,
            loop_end_seconds: 2.0,
            ..wrapper
        };
        assert_eq!(seconds_loop(empty), (2.0, 2.0));
        // Nothing to convert by.
        assert_eq!(
            seconds_loop(TransportEvent {
                tempo: 0.0,
                ..wrapper
            }),
            (0.0, 0.0)
        );
        // No seconds timeline claimed: the fields mean nothing and stay untouched.
        let beats_timeline_only = TransportEvent {
            flags: TransportFlags::HAS_TEMPO
                | TransportFlags::HAS_BEATS_TIMELINE
                | TransportFlags::IS_LOOP_ACTIVE,
            ..wrapper
        };
        assert_eq!(seconds_loop(beats_timeline_only), (0.0, 0.0));
    }

    #[test]
    fn the_validator_is_known_by_host_name_or_process_name() {
        assert!(answers_missing_input_note_port_with_output(
            Some("clap-validator"),
            "nova-host"
        ));
        assert!(answers_missing_input_note_port_with_output(
            None,
            "clap-validator"
        ));
        assert!(!answers_missing_input_note_port_with_output(
            Some("Bitwig Studio"),
            "BitwigAudioEngine"
        ));
        assert!(!answers_missing_input_note_port_with_output(None, "REAPER"));
    }

    #[test]
    fn the_reserved_range_starts_above_the_id_mask_and_the_invalid_id_is_never_exposable() {
        assert!(param_id_is_exposable(0x8000_0000, LoadedFormat::Clap));
        assert!(!param_id_is_exposable(0x8000_0000, LoadedFormat::Vst3));
        assert!(param_id_is_exposable(PARAM_ID_MASK, LoadedFormat::Vst3));
        for format in [LoadedFormat::Clap, LoadedFormat::Vst3, LoadedFormat::Auv2] {
            assert!(!param_id_is_exposable(CLAP_INVALID_ID, format));
        }
    }

    #[test]
    fn midi_channel_counts_are_held_to_one_through_sixteen() {
        let port = |midi_channels| NotePortInfo {
            id: 0,
            supported_dialects: NoteDialects::MIDI,
            preferred_dialect: NoteDialects::MIDI,
            name: String::new(),
            midi_channels,
        };
        assert_eq!(vst3_midi_channels(None), 1);
        assert_eq!(vst3_midi_channels(Some(&port(1))), 1);
        assert_eq!(vst3_midi_channels(Some(&port(16))), 16);
        // An MPE port has every channel, as in the native VST3 build.
        let mpe = NotePortInfo {
            supported_dialects: NoteDialects::MIDI | NoteDialects::MIDI_MPE,
            ..port(1)
        };
        assert_eq!(vst3_midi_channels(Some(&mpe)), 16);
        // Out-of-range declarations are held to what a VST3 event bus can state.
        assert_eq!(vst3_midi_channels(Some(&port(0))), 1);
        assert_eq!(vst3_midi_channels(Some(&port(40))), 16);
    }
}
