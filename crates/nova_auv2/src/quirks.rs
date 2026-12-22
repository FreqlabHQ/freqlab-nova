//! Host behaviours the AU backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. Code that works around a host goes through an entry here rather than checking
//! for the host itself.
//!
//! Some behaviours hosts rely on have no branch to go through, because the backend does
//! nothing where another unit would act, or acts on what the plugin says. They are
//! recorded here so that nobody adds the missing step:
//!
//! - **Live and REAPER uninitialize a unit to change its sample rate**, with its editor
//!   open, and initialize it again; an editor closed by `Uninitialize` disappears from under
//!   the user. So the editor lives with its view, not with initialization: `Uninitialize`
//!   leaves it open, a view detached from its window keeps it, and only the view's `dealloc`
//!   or the unit's close destroys it (`view::close_editor`, called from `Instance::close`
//!   only). Source: clap-wrapper #595
//!   (<https://github.com/free-audio/clap-wrapper/issues/595>). Stays: a host may
//!   re-initialize a unit at any time. Test: `checkEditorSurvivesReinitialize`
//!   (au_wrapper.cpp).
//! - **Those hosts set the MIDI output callback once**, before the first `Initialize`, and
//!   not again after re-initializing: `Uninitialize` keeps the callback and the event list
//!   block, as every other property outlives it. Whether those hosts would set them again
//!   is untested; keeping them is right either way. Stays. Test:
//!   `tests::the_midi_output_callback_outlives_uninitialize`.
//! - **Logic restores a project's state into units it has not initialized**: `ClassInfo`
//!   is taken in either state. Source: clap-wrapper 0.18 ("allow state save/restore before
//!   Initialize"). Stays: AU allows it. Test: `au_state_recall` (the wrapper's regression
//!   host), which restores a second instance before `AudioUnitInitialize`.
//! - **Logic reads the frame back inside the plugin's own resize request**: a resize the
//!   plugin asks for on the main thread sets the view's frame before the request returns
//!   (`view::request_resize`), instead of at the next tick. Source: Nova's AU work with
//!   Logic; the version wasn't recorded. Stays: sooner is right for every host. No
//!   automated test: it needs a plugin editor that asks for a size.
//! - **Hosts initialize units off the main thread** (pluginval does for every unit, and
//!   AU promises no thread for `AudioUnitInitialize`). A plugin that says its activation
//!   needs the main thread (`PluginInstance::activation_needs_main_thread`) is activated
//!   and deactivated there, the host's call waiting a bounded time
//!   (`nova_au_common::engine::main_hop`). Source: pluginval 1.x against the Dev Rack.
//!   Stays: the format allows it. Test: `main_hop` in `nova_au_common`'s tests.

use std::time::Duration;

use nova_plugin_api::ParamRescanFlags;

use crate::sys::{kAudioUnitProperty_ClassInfo, kAudioUnitProperty_PresentPreset};

/// **Quiet host restore.** pluginval's AU host, which DAWs built on the same hosting code
/// share, caches each parameter's value: it reads them all back after setting `ClassInfo`,
/// and its parameter event callback on the main thread writes the value the event carried,
/// read when the event was delivered, without a lock. A value-change event raised during
/// the restore and delivered after that read-back overwrites the restored value with
/// whatever the unit held at delivery, an older one when the host set a parameter just
/// before (pluginval's "Plugin state restoration" at strictness 10 failed in about one run
/// in thirty, on Dev Rack's 129 parameters).
///
/// So a restore the host started announces no per-parameter value changes, which is what
/// `AUBase::RestoreState` and the AU plugins built on that host's code (`restoringState` in
/// `sendAUEvent`) do: the host that set `ClassInfo` reads the values itself. Rescans that
/// change the parameter list or its names are still announced, as property changes.
///
/// Source: the host's `sendAllParametersChangedEvents` and `eventCallback`
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_processors_headless/format_types/juce_AudioUnitPluginFormatImpl.h#L1554>)
/// and its plugins' `RestoreState`
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_AU_1.mm#L872>).
/// Stays as long as AUBase and that host behave so (it is their convention, not a bug of
/// one host). Test: `quirks::tests::a_restore_announces_no_value_changes`, and pluginval's
/// state restoration test run repeatedly on Dev Rack.
pub(crate) fn quiet_host_restore(flags: ParamRescanFlags, restoring: bool) -> bool {
    restoring
        && !flags
            .intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO | ParamRescanFlags::TEXT)
}

/// **A restore announces the present preset only when it changed.** pluginval's AU host
/// answers a `PresentPreset` change on its main thread by re-reading every parameter and
/// notifying `kAUParameterListener_AnyParameter`, whose values are taken then and written
/// into its parameter cache when the events are delivered, later and without a lock. A host
/// that restores state from another thread, setting a parameter before each restore
/// (pluginval's state restoration tests), gets that sweep from one restore running while it
/// sets the next value, and the next restore's values overwritten by it: Dev Rack (129
/// parameters, so a long sweep) failed "Discrete parameter state restoration" or "Plugin
/// state restoration" at strictness 10 in 4 of 20 runs.
///
/// So the restore announces `PresentPreset` only when the restored name (or the factory
/// preset it replaces) differs from the present one, and after the load, as
/// `AUBase::RestoreState` does (it announces after restoring the parameters). The host
/// that set `ClassInfo` knows it did; a new name is still announced for its display.
///
/// Source: the host's `respondToPropertyChange`, `sendAllParametersChangedEvents` and
/// `eventCallback`
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_processors_headless/format_types/juce_AudioUnitPluginFormatImpl.h#L2128>);
/// `AUBase.cpp` (`RestoreState`). Stays while that host caches parameter values that way.
/// Test: `quirks::tests::a_restore_announces_only_a_new_preset`, and pluginval's state
/// tests on Dev Rack.
pub(crate) fn restore_changes_preset(number: i32, name: &str, restored_name: &str) -> bool {
    number != -1 || name != restored_name
}

/// **Logic doesn't listen to `ClassInfo`.** A plugin whose state changed where the host can't
/// see it (`mark_dirty`) must tell the host, which AU does with a `ClassInfo` change; Logic
/// ignores it, so its Compare button stayed dark. Logic hears the preset changing, so a dirty
/// state is announced as `ClassInfo` and `PresentPreset` (the preset itself is unchanged; a
/// host reading it gets the same answer).
///
/// Source: clap-wrapper's `onIdle` (Logic Pro 10.8 and 11). Remove when Logic listens to
/// `ClassInfo`. Test: `tests::a_dirty_state_is_announced_as_class_info_and_preset`.
pub(crate) const DIRTY_STATE_PROPERTIES: [u32; 2] = [
    kAudioUnitProperty_ClassInfo,
    kAudioUnitProperty_PresentPreset,
];

/// **Logic records nothing of a gesture a `PresentPreset` notification lands in.** So the
/// dirty-state notification ([`DIRTY_STATE_PROPERTIES`]) waits while the plugin has a
/// gesture open, for at most [`MARK_DIRTY_GESTURE_HOLD`] (an editor that never ends a
/// gesture can't keep the project clean forever). `held_for` is how long it has waited.
///
/// Source: clap-wrapper's `kMaxMarkDirtyHold`, seen in Logic Pro 11. Remove with the entry
/// above. Test: `quirks::tests::a_dirty_state_waits_for_open_gestures_a_while`.
pub(crate) fn dirty_state_waits(open_gestures: u32, held_for: Duration) -> bool {
    open_gestures > 0 && held_for < MARK_DIRTY_GESTURE_HOLD
}

const MARK_DIRTY_GESTURE_HOLD: Duration = Duration::from_secs(5);

/// **Live shows the bypass parameter, not the bypass property.** When a host sets
/// `kAudioUnitProperty_BypassEffect`, parameter listeners hear the bypass parameter change
/// too, or Live's parameter display stays on while the effect processes (Live 12.4 sets the
/// property on then off when inserting an AU).
///
/// Source: clap-wrapper's `SetBypassEffect` (macOS 14.8, Live 12.4.6). Stays: one control
/// should read the same both ways in every host. Test: `checkBypassPropertyReachesListeners`
/// (au_wrapper.cpp).
pub(crate) fn bypass_property_change(instance: &crate::instance::Instance, param_id: u32) {
    instance.notify_param(crate::sys::EVENT_PARAMETER_VALUE_CHANGE, param_id);
}

/// **Logic takes seconds over a new `ParameterList`, `ParameterInfo` or `ClassInfo`** (it
/// rebuilds its automation lanes and control surfaces), so a rescan that changed only
/// values is announced parameter by parameter to the parameter listeners, and the property
/// changes are kept for rescans that changed the list, the parameters' info or their text.
/// True when the property changes are needed.
///
/// Source: Nova's AU work with Logic; the version wasn't recorded. Stays: listeners are
/// the narrower notification in every host. Test:
/// `quirks::tests::a_value_rescan_spares_the_host_a_new_parameter_list`.
pub(crate) fn rescan_changes_properties(flags: ParamRescanFlags) -> bool {
    flags.intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO | ParamRescanFlags::TEXT)
}

/// **AU Lab shows no parameter name unless the C name is empty.** `AudioUnitParameterInfo`
/// carries a 52-byte C name and a CFString; with both filled AU Lab draws the C one, cut at
/// 51 bytes, and with the C one zeroed every host reads the CFString (the parameter's flags
/// say it has one). Returns the two fields; the string is a +1 reference the host releases.
///
/// Source: Nova's AU work with AU Lab; the version wasn't recorded. Stays: one name is
/// enough for every host. Test:
/// `quirks::tests::a_parameter_is_named_by_its_cf_string_alone`.
pub(crate) fn parameter_name_fields(
    param: &crate::params::Param,
) -> (
    [std::ffi::c_char; 52],
    *const objc2_core_foundation::CFString,
) {
    ([0; 52], crate::cf::retained_ptr(&param.name))
}

/// **Two read-only properties take writes** (`MIDIOutputCallbackInfo` and
/// `SupportsStartStopNote`): the clap-wrapper builds every earlier Nova AU came from
/// answered `noErr`, and a host that writes them (none is identified) would start logging
/// errors against a unit that used to load cleanly.
///
/// Source: the clap-wrapper builds' behaviour; why they took the writes isn't recorded.
/// Remove once a pass through the DAWs with the writes refused shows no host makes them.
/// Test:
/// `tests::writes_to_two_read_only_properties_are_accepted`.
pub(crate) fn read_only_writes_are_accepted() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_announces_no_value_changes() {
        assert!(quiet_host_restore(ParamRescanFlags::VALUES, true));
        assert!(!quiet_host_restore(ParamRescanFlags::VALUES, false));
        assert!(!quiet_host_restore(
            ParamRescanFlags::VALUES | ParamRescanFlags::INFO,
            true
        ));
        assert!(!quiet_host_restore(ParamRescanFlags::LIST, true));
    }

    #[test]
    fn a_restore_announces_only_a_new_preset() {
        assert!(!restore_changes_preset(-1, "Untitled", "Untitled"));
        assert!(restore_changes_preset(-1, "Untitled", "Warm Pad"));
        assert!(
            restore_changes_preset(3, "Warm Pad", "Warm Pad"),
            "a factory preset replaced"
        );
    }

    #[test]
    fn a_dirty_state_waits_for_open_gestures_a_while() {
        assert!(dirty_state_waits(1, Duration::ZERO));
        assert!(dirty_state_waits(3, Duration::from_secs(1)));
        assert!(
            !dirty_state_waits(1, MARK_DIRTY_GESTURE_HOLD),
            "a gesture that never ends doesn't hold the notification forever"
        );
        assert!(!dirty_state_waits(0, Duration::ZERO), "nothing to wait for");
    }

    #[test]
    fn a_value_rescan_spares_the_host_a_new_parameter_list() {
        assert!(!rescan_changes_properties(ParamRescanFlags::VALUES));
        assert!(rescan_changes_properties(
            ParamRescanFlags::VALUES | ParamRescanFlags::TEXT
        ));
        assert!(rescan_changes_properties(ParamRescanFlags::LIST));
        assert!(rescan_changes_properties(ParamRescanFlags::INFO));
    }

    #[test]
    fn a_parameter_is_named_by_its_cf_string_alone() {
        use crate::params::{Clumps, ParamTable};
        use crate::sys::AudioUnitParameterOptions;
        use nova_plugin_api::{ParamInfo, PluginParamsQuery, PluginResult};

        struct OneParam;
        impl PluginParamsQuery for OneParam {
            fn count(&self) -> u32 {
                1
            }
            fn get_info(&self, index: u32) -> Option<ParamInfo> {
                (index == 0).then(|| ParamInfo {
                    id: 7,
                    name: "A name longer than the fifty-two bytes the C field holds".into(),
                    module: String::new(),
                    unit: String::new(),
                    min_value: 0.0,
                    max_value: 1.0,
                    default_value: 0.0,
                    flags: nova_plugin_api::ParamFlags::default(),
                })
            }
            fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
                Ok(0.0)
            }
            fn value_to_text(&self, _param_id: u32, value: f64) -> PluginResult<String> {
                Ok(value.to_string())
            }
            fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
                Ok(0.0)
            }
        }

        let table = ParamTable::build(&OneParam, &Clumps::default());
        let param = table.get(7).expect("the parameter");
        let (c_name, cf_name) = parameter_name_fields(param);
        assert!(c_name.iter().all(|&byte| byte == 0));
        // SAFETY: the +1 reference the entry returned, taken back here.
        let cf_name = unsafe {
            objc2_core_foundation::CFRetained::from_raw(
                std::ptr::NonNull::new(cf_name.cast_mut()).expect("a string"),
            )
        };
        assert_eq!(
            cf_name.to_string(),
            "A name longer than the fifty-two bytes the C field holds"
        );
        assert!(
            param
                .flags
                .contains(AudioUnitParameterOptions::Flag_HasCFNameString),
            "the flag that tells hosts to read the string"
        );
    }
}
