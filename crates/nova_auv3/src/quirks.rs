//! Host behaviours the AUv3 backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. Code that works around a host goes through an entry here rather than checking
//! for the host itself. What both Audio Unit backends answer is in
//! `nova_au_common::quirks`.
//!
//! Four behaviours hosts rely on have no branch to go through, because they are the order
//! the backend does things in. They are recorded here so that nobody reorders them:
//!
//! - **A host asks the view controller for its view before or after it asks for the unit**
//!   (clap-wrapper #553, <https://github.com/free-audio/clap-wrapper/issues/553>): the
//!   editor is made by whichever comes second (`view::attach_when_ready`). Stays: the API
//!   promises no order. Test: the container app's self-test (`container`), which asks for
//!   the view after the unit; the other order has no automated test.
//! - **Hosts open the editor's window at `preferredContentSize` before the view is shown**
//!   (clap-wrapper #519, <https://github.com/free-audio/clap-wrapper/issues/519>, where the
//!   window opened at a 400 by 500 placeholder): the controller answers the editor's size
//!   as soon as there is a unit. Stays. Test: the container app's self-test prints the size
//!   it reads.
//! - **Hosts deallocate and allocate render resources again to change the sample rate**,
//!   with the editor open: `deallocateRenderResources` leaves the editor alone, and only the
//!   controller's `dealloc` or the unit's close destroys it. Stays: the same as the AU v2
//!   build's rule for `Uninitialize`. No automated test: an editor needs a host process.
//! - **Hosts allocate render resources off the main thread** (out of process the call
//!   arrives on the extension's XPC connection, and AUv3 promises no thread for it). A
//!   plugin that says its activation needs the main thread
//!   (`PluginInstance::activation_needs_main_thread`) is activated and deactivated there,
//!   the host's call waiting a bounded time (`nova_au_common::engine::main_hop`). Source:
//!   the AU v2 build under pluginval with the Dev Rack; not seen in an AUv3 host.
//!   Stays: the API allows it. Test: `main_hop` in `nova_au_common`'s tests.

use objc2_audio_toolbox::AudioUnitParameterOptions;

/// **Live released a v3 parameter's name twice** when the parameter carried the AU v2
/// flags that say its name is a CFString the host must release (`HasCFNameString`,
/// `CFNameRelease`). A v3 parameter's name is an `NSString` the tree owns, so those two
/// flags are left out of the flags the AU v2 build reports; every other flag is the same.
///
/// Source: clap-wrapper #514 (<https://github.com/free-audio/clap-wrapper/issues/514>),
/// Live 12 on macOS. Stays: the flags are wrong for a name the host doesn't own. Test:
/// `quirks::tests::a_v3_parameter_does_not_ask_the_host_to_release_its_name`.
pub(crate) fn v3_flags(v2_flags: AudioUnitParameterOptions) -> AudioUnitParameterOptions {
    AudioUnitParameterOptions(
        v2_flags.0
            & !(AudioUnitParameterOptions::Flag_HasCFNameString.0
                | AudioUnitParameterOptions::Flag_CFNameRelease.0),
    )
}

/// **AudioToolbox's v2 bridge sets a user preset the unit has never stored** when a
/// v2-API host sets `PresentPreset` with only a name: a negative number and a name, for
/// which `-[AUAudioUnit presetStateFor:error:]` raises an Objective-C exception instead
/// of answering an error. The state is asked for only when the base class lists the
/// preset (`userPresets`, by number and name); otherwise the preset becomes the present
/// one by name alone, as the AU v2 build takes `PresentPreset`.
///
/// Source: Nova's AUv3 work, where the exception took the extension down; the host that
/// set the name-only preset was not recorded. Unverified against current systems. Remove
/// once `presetStateFor:error:` answers an error for a preset it doesn't keep. Test:
/// `quirks::tests::only_a_preset_the_base_class_keeps_is_asked_for_its_state`.
pub(crate) fn user_preset_has_state(kept: &[(isize, String)], number: isize, name: &str) -> bool {
    kept.iter()
        .any(|(kept_number, kept_name)| *kept_number == number && kept_name == name)
}

/// **Hosts keep the `AUParameter`s they were given**, so a tree the unit replaces may not
/// reach them: Logic stopped calling the new tree's value observer, and host automation
/// no longer reached the plugin. The tree is replaced only when the parameter list or a
/// parameter's info (name, range, flags) changed, which a tree can't say otherwise; a
/// rescan of value text alone keeps it, as the text comes through the tree's string
/// callback whenever a host asks. An indexed parameter's value strings, fixed when the
/// tree is made, then keep their old text until the next new tree.
///
/// Source: Apple developer forums 72168 and 829767 (Logic, AUv3; an Apple engineer says
/// listener fixes are in a recent seed). Remove once hosts follow a replaced tree. Test:
/// `quirks::tests::only_a_new_list_or_new_info_replaces_the_tree`.
pub(crate) fn tree_rebuilt_for(flags: nova_plugin_api::ParamRescanFlags) -> bool {
    use nova_plugin_api::ParamRescanFlags;
    flags.intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_list_or_new_info_replaces_the_tree() {
        use nova_plugin_api::ParamRescanFlags;
        assert!(tree_rebuilt_for(ParamRescanFlags::LIST));
        assert!(tree_rebuilt_for(
            ParamRescanFlags::INFO | ParamRescanFlags::TEXT
        ));
        assert!(!tree_rebuilt_for(ParamRescanFlags::TEXT));
        assert!(!tree_rebuilt_for(ParamRescanFlags::VALUES));
    }

    #[test]
    fn a_v3_parameter_does_not_ask_the_host_to_release_its_name() {
        let v2 = AudioUnitParameterOptions(
            AudioUnitParameterOptions::Flag_HasCFNameString.0
                | AudioUnitParameterOptions::Flag_CFNameRelease.0
                | AudioUnitParameterOptions::Flag_IsReadable.0
                | AudioUnitParameterOptions::Flag_IsWritable.0,
        );
        let v3 = v3_flags(v2);
        assert!(!v3.contains(AudioUnitParameterOptions::Flag_HasCFNameString));
        assert!(!v3.contains(AudioUnitParameterOptions::Flag_CFNameRelease));
        assert!(v3.contains(AudioUnitParameterOptions::Flag_IsReadable));
        assert!(v3.contains(AudioUnitParameterOptions::Flag_IsWritable));
    }

    #[test]
    fn only_a_preset_the_base_class_keeps_is_asked_for_its_state() {
        let kept = [(-1, "Warm".to_owned()), (-2, "Bright".to_owned())];
        assert!(user_preset_has_state(&kept, -2, "Bright"));
        assert!(
            !user_preset_has_state(&kept, -2, "Warm"),
            "another preset's name"
        );
        assert!(
            !user_preset_has_state(&kept, -3, "Bright"),
            "another's number"
        );
        assert!(
            !user_preset_has_state(&[], -1, "Untitled"),
            "the bridge's name-only preset"
        );
    }
}
