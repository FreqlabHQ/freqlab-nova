//! Host behaviours the AAX backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. No entry matches a host by name: each acts on what the host did or said.

use nova_plugin_api::{AaxAuxOutput, GuiSize};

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
/// Source: another AAX implementation gives AudioSuite instances its main output bus alone
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_AAX.cpp#L1891>).
/// Unverified in Pro Tools here. Remove if AudioSuite is found to allocate the aux stems'
/// channels. Test:
/// `an_audiosuite_instance_writes_the_main_stem_only` (tests/hostile_host/mod.rs).
pub(crate) fn aux_stems_in_use(audiosuite: bool, accepted: usize) -> usize {
    if audiosuite { 0 } else { accepted }
}

/// **Older control surfaces can't cope with many parameter steps** (EUCON with Pro Tools
/// 12.4, and Avid S6 before version 2.1), and AAX wants a positive step count even for a
/// continuous parameter. Continuous parameters report this count; stepped ones report
/// their own.
///
/// Source: another AAX implementation caps every parameter's step count at 2048 for these
/// surfaces
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_AAX.cpp#L1718>).
/// Unverified in Pro Tools here. Remove once those surfaces are out of use; a continuous
/// parameter still needs some count then. Test:
/// `params::tests::ids_values_and_the_backend_bypass`.
pub(crate) const CONTINUOUS_STEPS: i32 = 2048;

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
