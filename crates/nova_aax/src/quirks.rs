//! Host behaviours the AAX backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. No entry matches a host by name: each acts on what the host did or said.

use nova_plugin_api::{AaxAuxOutput, GuiSize};

use crate::sys::{
    AAX_CPropertyValue, AAX_CTypeID, AAX_EDataInPortType, AAX_EProperty,
    AAX_eDataInPortType_Buffered, AAX_eNotificationEvent_ASProcessingState,
    AAX_eProperty_Constraint_AlwaysProcess, AAX_eProperty_LatencyContribution,
};

/// **Pro Tools sets automated values a buffer or two before their audio.** It calls
/// `UpdateParameterNormalizedValue` on the main thread ahead of the block the value belongs
/// to (reports measure 1–2 host buffers, up to ~2800 samples at a 32-sample buffer), so a
/// value applied when it arrives is early, and offline and real-time renders differ. The
/// backend numbers each value as it arrives and has `GenerateCoefficients` post the latest
/// number to a data-in port of this type; the host delivers the packet in time with the
/// audio, and the algorithm only takes values the packet it sees has released
/// (`instance::changes`). A buffered port delivers the latest packet timed at or before
/// the block, which a number that only grows needs.
///
/// Source: `AAX_EDataInPortType` and `GenerateCoefficients` in the SDK
/// (`Interfaces/AAX_Enums.h`, `Interfaces/AAX_IACFEffectParameters.h`); the SDK's
/// "Fixing timing issues due to shared data"; developer reports of the early values. Not
/// yet measured in Pro Tools here. Stays while Pro Tools sends values ahead. Tests:
/// `instance::changes::tests`, `automation_reaches_the_plugin_with_the_block_its_packet_comes_with`
/// (tests/hostile_host/timing.rs).
pub(crate) const RELEASE_PORT_TYPE: AAX_EDataInPortType = AAX_eDataInPortType_Buffered;

/// **A host that never delivers the release packet** (none is known; a host that doesn't
/// call `GenerateCoefficients`, or ignores data-in ports) would otherwise hold the plug-in's
/// values back for good. A value waits at most this many frames for its packet (about a
/// third of a second at 48 kHz, longer than any early value measured in Pro Tools) and is
/// then taken. While nothing processes, the main thread flushes values as before.
///
/// Source: defensive; the SDK says the host calls `GenerateCoefficients` after parameter
/// updates. Stays: it costs nothing while packets arrive. Tests:
/// `instance::changes::tests::a_change_no_packet_releases_goes_after_the_wait_limit`,
/// `a_host_that_delivers_no_packet_still_gets_its_values_through`
/// (tests/hostile_host/timing.rs).
pub(crate) const PACKET_WAIT_LIMIT: u32 = 16_384;

/// Whether a value has waited for its packet past [`PACKET_WAIT_LIMIT`].
pub(crate) fn release_overdue(waited_frames: u32) -> bool {
    waited_frames >= PACKET_WAIT_LIMIT
}

/// **Pro Tools' playhead position isn't delay-compensated.** `GetCurrentTickPosition`
/// runs ahead of what the plug-in's output is heard with by the plug-in's and the track's
/// compensation, so tempo-synced LFOs and arpeggiators run early; and while stopped it
/// jumps about rather than sitting where playback will start. The position is read at the
/// block's timeline sample instead (`GetCustomTickPosition` of
/// `GetCurrentNativeSampleLocation`) while playing, and at the edit selection's start
/// (`GetTimelineSelectionStartPosition`) while stopped, falling back to the block's sample
/// when the host has no selection to give.
///
/// Source: developer reports, and another AAX implementation's fix for them; the calls
/// are `AAX_IACFTransport` (`Interfaces/AAX_IACFTransport.h` in the SDK). Not yet measured
/// in Pro Tools here. Stays while the playhead position is uncompensated. Tests:
/// `transport::tests`.
pub(crate) fn timeline_sample(
    playing: bool,
    block_sample: impl FnOnce() -> Option<i64>,
    selection_start: impl FnOnce() -> Option<i64>,
) -> Option<i64> {
    if playing {
        block_sample()
    } else {
        selection_start().or_else(block_sample)
    }
}

/// **Pro Tools doesn't report an AudioSuite render as offline mode.** The offline-mode
/// notifications cover bounces only; an AudioSuite render is announced as processing-state
/// changes (passes, inside pass groups), which the backend turns into the offline render
/// mode too, so a plug-in with a higher-quality offline path uses it for AudioSuite.
/// Media Composer sends neither for AudioSuite, per the SDK.
///
/// Source: `AAX_eNotificationEvent_ASProcessingState` and `AAX_EProcessingState`
/// (`Interfaces/AAX_Enums.h` in the SDK). Not yet seen in Pro Tools here. Stays while
/// AudioSuite is reported this way. Tests: `instance::render::tests`,
/// `an_audiosuite_pass_renders_offline` (tests/hostile_host/plugin_to_host.rs).
pub(crate) const AUDIOSUITE_PROCESSING_STATE: AAX_CTypeID =
    AAX_eNotificationEvent_ASProcessingState;

/// **Pro Tools writes automation only for a control that is touched.** A value the plug-in
/// sets outside a gesture of its own (from its DSP, a MIDI mapping, a preset morph) would
/// otherwise be dropped while recording, or fight playback. Such a value gets a touch and a
/// release of its own around its set request, as the AAX Library's parameters do for every
/// value; a value inside the plug-in's gesture is requested alone.
///
/// Source: the automation delegate's touch, set request and release sequence
/// (`Interfaces/AAX_IAutomationDelegate.h` in the SDK). Not yet seen in Pro Tools here.
/// Stays. Tests: `a_value_the_plugin_sets_outside_a_gesture_is_touched_and_released`,
/// `a_value_inside_a_gesture_is_not_touched_again` (tests/hostile_host/plugin_to_host.rs).
pub(crate) fn needs_own_touch(in_plugin_gesture: bool) -> bool {
    !in_plugin_gesture
}

/// **Pro Tools' Dynamic Plug-In Processing stops a chain whose input has gone silent**,
/// cutting a reverb's or a delay's tail, silencing generators and freezing meters: AAX
/// Native has no tail property to tell it otherwise. A plug-in whose descriptor asks for it
/// (plugin.toml `aax_always_process`, on by default for reverb and delay effects) sets
/// `Constraint_AlwaysProcess`, which keeps the whole chain processing (at a CPU cost to
/// it, so it isn't set for every plug-in).
///
/// **Pro Tools may miss a latency reported only at run time** ("may not be recognized by
/// the host application in all circumstances"): a nonzero latency at creation (plugin.toml
/// `aax_latency`) is described as `LatencyContribution`, and `SetSignalLatency` still
/// reports the plug-in's own value when an instance is created and when it changes.
///
/// Both go on each component's map, where hosts read process-level properties;
/// `AlwaysProcess` also goes on the effect's, where the SDK documents it.
///
/// Source: `AAX_eProperty_Constraint_AlwaysProcess` and `AAX_eProperty_LatencyContribution`
/// (`Interfaces/AAX_Properties.h` in the SDK); developer reports of tails cut by dynamic
/// processing. Not yet seen in Pro Tools here. Stays while AAX has no tail property. Tests:
/// `quirks::tests::always_process_and_the_initial_latency_are_described_when_asked_for`,
/// `the_chunk_and_transport_properties_are_set_on_the_effect_and_its_components`
/// (tests/hostile_host/mod.rs).
pub(crate) fn processing_properties(
    always_process: bool,
    latency: u32,
) -> Vec<(AAX_EProperty, AAX_CPropertyValue)> {
    let mut properties = Vec::new();
    if always_process {
        properties.push((AAX_eProperty_Constraint_AlwaysProcess, 1));
    }
    if latency > 0 {
        let latency = AAX_CPropertyValue::try_from(latency).unwrap_or(AAX_CPropertyValue::MAX);
        properties.push((AAX_eProperty_LatencyContribution, latency));
    }
    properties
}

/// **A host may refuse `AddAuxOutputStem`** (which hosts do is not recorded). The refusal
/// doesn't fail the component: the stems before the first refusal are the ones the host has
/// output channels for, and the instance routes to those only. A stem after a refused one is
/// not offered, so the accepted stems are always the first ones, in order, as the routing
/// places them after the main stem's channels. Returns how many were accepted.
///
/// Source: `AAX_IACFComponentDescriptor::AddAuxOutputStem` answers an `AAX_Result`
/// (`Interfaces/AAX_IACFComponentDescriptor.h` in the SDK). Stays while a host can
/// refuse. Tests: `quirks::tests::aux_stems_are_counted_up_to_the_first_refusal`, and
/// `a_refused_aux_stem_gets_no_output_channels` (tests/hostile_host/mod.rs), which
/// renders through a host that refused.
pub(crate) fn aux_stems_the_host_accepts(
    aux_outputs: &[AaxAuxOutput],
    mut add: impl FnMut(&AaxAuxOutput) -> bool,
) -> usize {
    aux_outputs.iter().take_while(|aux| add(aux)).count()
}

/// **AudioSuite gives an instance no aux output channels**, though the component it
/// instantiates is the one whose aux stems the host accepted for real-time use: an
/// AudioSuite pass renders the selection's channels only. An AudioSuite instance routes
/// every aux port to scratch.
///
/// Source: another AAX implementation gives AudioSuite instances its main output bus
/// alone. Unverified in Pro Tools here. Remove if AudioSuite is found to allocate the aux stems'
/// channels. Test:
/// `an_audiosuite_instance_writes_the_main_stem_only` (tests/hostile_host/mod.rs).
pub(crate) fn aux_stems_in_use(audiosuite: bool, accepted: usize) -> usize {
    if audiosuite { 0 } else { accepted }
}

/// **The AAX Validator fails a parameter with more than 2048 steps** ("Number of parameter
/// steps exceeds limit"; 2049 fails), and older control surfaces can't cope with more
/// (EUCON with Pro Tools 12.4, Avid S6 before version 2.1). AAX also wants a positive step
/// count for a continuous parameter. Continuous parameters report this count; stepped ones
/// report their own, capped at it (an integer 0..10000 reports 2048, not 10001).
///
/// Source: developer reports of the Validator's limit; another AAX implementation caps
/// every parameter at 2048. Not yet run through the Validator here. Stays while the
/// Validator has the limit. Tests: `params::tests::ids_values_and_the_backend_bypass`,
/// `params::tests::a_stepped_range_reports_at_most_the_validators_limit`.
pub(crate) const MAX_STEPS: i32 = 2048;

/// **A host may ask for the view's size before it gives the view a container**, to size
/// the window it then attaches. An editor only knows its size once it exists, so it is
/// created for the first size query, and a size is answered only for an editor that
/// could be created.
///
/// Source: `AAX_IACFEffectGUI` (`Interfaces/AAX_IACFEffectGUI.h` in the SDK) sets no
/// order between `GetViewSize` and `SetViewContainer`, so either may come first. Which
/// order Pro Tools uses is not recorded: nothing has run in it here. Stays: creating the
/// editor at whichever call comes first is right in any order. Test:
/// `the_view_size_is_answered_before_the_view_has_a_container`
/// (tests/hostile_host/mod.rs).
pub(crate) fn size_before_attach(
    ensure_created: impl FnOnce() -> bool,
    size: impl FnOnce() -> Option<GuiSize>,
) -> Option<GuiSize> {
    if ensure_created() { size() } else { None }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn aux() -> [AaxAuxOutput; 3] {
        [AaxAuxOutput {
            name: c"Aux".as_ptr(),
            format: 2,
        }; 3]
    }

    #[test]
    fn always_process_and_the_initial_latency_are_described_when_asked_for() {
        assert!(processing_properties(false, 0).is_empty());
        assert_eq!(
            processing_properties(true, 64),
            [
                (AAX_eProperty_Constraint_AlwaysProcess, 1),
                (AAX_eProperty_LatencyContribution, 64)
            ]
        );
        assert_eq!(
            processing_properties(false, u32::MAX),
            [(AAX_eProperty_LatencyContribution, AAX_CPropertyValue::MAX)]
        );
    }

    #[test]
    fn aux_stems_are_counted_up_to_the_first_refusal() {
        assert_eq!(aux_stems_the_host_accepts(&aux(), |_| true), 3);
        assert_eq!(aux_stems_the_host_accepts(&aux(), |_| false), 0);
        // A host that refuses the second stem is not offered the third: it would land
        // where the routing expects the second.
        let offered = Cell::new(0);
        let accepted = aux_stems_the_host_accepts(&aux(), |_| {
            offered.set(offered.get() + 1);
            offered.get() != 2
        });
        assert_eq!((accepted, offered.get()), (1, 2));
    }
}
