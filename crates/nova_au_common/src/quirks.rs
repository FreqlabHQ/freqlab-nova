//! Host behaviours both Audio Unit backends answer, one named entry each. A backend's own
//! are in its `quirks` module.
//!
//! Every entry says which hosts behave so, what they do, how the backends answer, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place.

use nova_plugin_api::GuiSize;

const SAMPLE_TIME_VALID: u32 = crate::sys::AudioTimeStampFlags::SampleTimeValid.bits();

/// The Audio Unit API a front end speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuApi {
    /// AU v2: the `AudioComponent` plug-in interface (`nova_auv2`).
    V2,
    /// AUv3: an `AUAudioUnit` subclass (`nova_auv3`).
    V3,
}

/// **Hosts ask a unit for one block several times**: once per output bus, and some read a
/// bus twice. The unit must run the plugin once and serve the other requests from that
/// block, and all that tells a new block from the same one asked again is the render's
/// sample time. Whether a time stamp's sample time says which block a render is depends on
/// the API:
///
/// - **AU v2: always.** `AUBase::NeedsToRender` compares sample times without reading the
///   stamp's flags, so every v2 host already gets one render per sample time from units
///   built on it, valid flag or not.
/// - **AUv3: only when the stamp says its sample time is valid** (`SampleTimeValid` is the
///   host's to set). `AUAudioUnit` has no such precedent, and without a valid sample time
///   nothing identifies the block, so every render runs the plugin.
///
/// `time_stamp_flags` is the stamp's `mFlags`.
///
/// Source: `AUBase.h` in Apple's AudioUnitSDK (`NeedsToRender`,
/// <https://github.com/apple/AudioUnitSDK/blob/main/include/AudioUnitSDK/AUBase.h>);
/// `CoreAudioBaseTypes.h` (`kAudioTimeStampSampleTimeValid`). No AUv3 host is known to
/// render without sample times: that half keeps such a host's units rendering every call.
/// Remove it if AUv3 hosts are confirmed to always set the flag. Tests:
/// `quirks::tests::a_v2_stamp_always_identifies_a_block_a_v3_stamp_only_with_a_sample_time`,
/// the engine's `one_sample_time_is_one_block_whichever_buffers_ask_for_it` and
/// `a_host_whose_stamps_identify_nothing_gets_every_render_processed`, and the AUv3
/// backend's `one_sample_time_is_processed_once_unless_the_stamp_has_none`.
pub fn stamp_identifies_block(api: AuApi, time_stamp_flags: u32) -> bool {
    match api {
        AuApi::V2 => true,
        AuApi::V3 => time_stamp_flags & SAMPLE_TIME_VALID != 0,
    }
}

/// **Hosts resize the editor's view without asking** (Logic's window corner drags the
/// `NSView`'s frame; AUv3 hosts lay the controller's view out). The view takes the nearest
/// size the plugin allows, on its aspect ratio, and the host follows the frame the view
/// ends up with. A plugin that can't resize, or refuses to adjust, keeps the host's size.
///
/// Source: Nova's AU work with Logic; the version wasn't recorded. Stays: a view must
/// answer a frame whoever sets it. Tests:
/// `quirks::tests::a_frame_the_host_sets_becomes_a_size_the_plugin_allows`, and
/// `checkEditorResize` (au_wrapper.cpp), which sets sizes on the AU v2 view.
pub fn frame_size_from_host(
    requested: GuiSize,
    can_resize: bool,
    adjust: impl FnOnce(GuiSize) -> Option<GuiSize>,
) -> GuiSize {
    if !can_resize {
        return requested;
    }
    adjust(requested).unwrap_or(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_the_host_sets_becomes_a_size_the_plugin_allows() {
        let asked = GuiSize {
            width: 801,
            height: 333,
        };
        let allowed = GuiSize {
            width: 800,
            height: 400,
        };
        assert_eq!(
            frame_size_from_host(asked, true, |_| Some(allowed)),
            allowed
        );
        assert_eq!(
            frame_size_from_host(asked, false, |_| panic!("a fixed editor isn't asked")),
            asked
        );
        assert_eq!(frame_size_from_host(asked, true, |_| None), asked);
    }

    #[test]
    fn a_v2_stamp_always_identifies_a_block_a_v3_stamp_only_with_a_sample_time() {
        const HOST_TIME_VALID: u32 = 1 << 1;
        for flags in [0, HOST_TIME_VALID, SAMPLE_TIME_VALID] {
            assert!(stamp_identifies_block(AuApi::V2, flags));
        }
        assert!(stamp_identifies_block(AuApi::V3, SAMPLE_TIME_VALID));
        assert!(stamp_identifies_block(
            AuApi::V3,
            SAMPLE_TIME_VALID | HOST_TIME_VALID
        ));
        assert!(!stamp_identifies_block(AuApi::V3, 0));
        assert!(
            !stamp_identifies_block(AuApi::V3, HOST_TIME_VALID),
            "a host time alone"
        );
    }
}
