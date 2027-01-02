use std::ffi::CStr;
use std::slice;
use std::sync::atomic::Ordering;

use clap_sys::ext::audio_ports::{CLAP_PORT_MONO, CLAP_PORT_STEREO};
use clap_sys::ext::configurable_audio_ports::{
    clap_audio_port_configuration_request, clap_plugin_configurable_audio_ports,
};
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_bool;
use super::{PluginInstanceState, Via};
use crate::convert::ambisonic_from_clap;
use nova_host_context::LoadedFormat;
use nova_plugin_api::layout::SpeakerMask;
use nova_plugin_api::{AudioPortConfigRequest, AudioPortType, PluginSurroundExtension};

pub(super) static CONFIGURABLE_AUDIO_PORTS: clap_plugin_configurable_audio_ports =
    clap_plugin_configurable_audio_ports {
        can_apply_configuration: Some(configurable_audio_ports_can_apply_configuration),
        apply_configuration: Some(configurable_audio_ports_apply_configuration),
    };

unsafe extern "C" fn configurable_audio_ports_can_apply_configuration(
    plugin: *const clap_plugin,
    requests: *const clap_audio_port_configuration_request,
    request_count: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, configurable_audio_ports)) = (unsafe {
            PluginInstanceState::extension(
                plugin,
                "configurable_audio_ports.can_apply",
                Via::MainThread,
                |runtime| runtime.configurable_audio_ports.as_ref(),
            )
        }) else {
            return false;
        };
        // A layout change would break an ActiveProcessor's buffer views, so it is refused
        // while one exists or the lifecycle is busy. Wrappers may skip or delay
        // start/stop_processing, so those don't count. The plugin can then assume the layout
        // holds for the life of any ActiveProcessor.
        if instance.is_processor_active() || instance.lifecycle_busy.load(Ordering::Acquire) {
            log::warn!(
                "configurable_audio_ports.can_apply: rejected while processor/lifecycle is busy"
            );
            return false;
        }
        // SAFETY: the host's request array of `request_count` entries, valid for the call.
        if !unsafe { maps_are_offered(plugin, instance.loaded_format(), requests, request_count) } {
            log::debug!("configurable_audio_ports.can_apply: a channel map no layout has");
            return false;
        }
        // SAFETY: the host's request array of `request_count` entries, valid for the call.
        let Some(requests) = (unsafe { convert_requests(requests, request_count) }) else {
            log::warn!(
                "configurable_audio_ports.can_apply: invalid requests count={request_count}"
            );
            return false;
        };
        let can_apply = configurable_audio_ports.can_apply_audio_port_configuration(&requests);
        log::debug!(
            "configurable_audio_ports.can_apply: request_count={request_count} result={can_apply}"
        );
        can_apply
    })
}

unsafe extern "C" fn configurable_audio_ports_apply_configuration(
    plugin: *const clap_plugin,
    requests: *const clap_audio_port_configuration_request,
    request_count: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, configurable_audio_ports)) = (unsafe {
            PluginInstanceState::extension(
                plugin,
                "configurable_audio_ports.apply",
                Via::MainThread,
                |runtime| runtime.configurable_audio_ports.as_ref(),
            )
        }) else {
            return false;
        };
        // SAFETY: the host's request array of `request_count` entries, valid for the call.
        if !unsafe { maps_are_offered(plugin, instance.loaded_format(), requests, request_count) } {
            log::debug!("configurable_audio_ports.apply: a channel map no layout has");
            return false;
        }
        // SAFETY: the host's request array of `request_count` entries, valid for the call.
        let Some(requests) = (unsafe { convert_requests(requests, request_count) }) else {
            log::warn!("configurable_audio_ports.apply: invalid requests count={request_count}");
            return false;
        };

        // The same checks as `can_apply`, for hosts that skip it. Checking and applying under
        // one lifecycle guard keeps `activate()` from snapshotting a stale layout just after
        // the processor-absent check.
        let Some(_guard) = instance.try_enter_lifecycle() else {
            log::warn!("configurable_audio_ports.apply: rejected while lifecycle is busy");
            return false;
        };
        if instance.is_processor_active() {
            log::warn!("configurable_audio_ports.apply: rejected while processor is busy");
            return false;
        }

        match configurable_audio_ports.apply_audio_port_configuration(&requests) {
            Ok(()) => {
                log::debug!(
                    "configurable_audio_ports.apply: applied request_count={request_count}"
                );
                true
            }
            Err(error) => {
                // Wrappers probe many layouts (the AU wrapper tries 64); a refusal is routine.
                log::debug!("configurable_audio_ports.apply: rejected by plugin: {error}");
                false
            }
        }
    })
}

/// Whether each surround request's channel map from a CLAP host is one the plugin has,
/// speaker for speaker in order.
///
/// CLAP has the plugin report back the map it took (`surround.get_channel_map`), which a
/// layout without speakers (discrete) can't do, so such a map is refused. Nova's surround
/// layouts list their speakers in CLAP's ascending order (nova_manifest's
/// `positions_ascend_and_match_channel_counts`).
///
/// Under a format wrapper the map stands for the host's arrangement, which may mean only a
/// count, so the core's rule applies (`ChannelLayout::accepts`); the wrapper asks again by
/// count alone when a map is refused.
///
/// # Safety
///
/// As [`convert_requests`]; `plugin` as [`PluginInstanceState::from_plugin`].
unsafe fn maps_are_offered(
    plugin: *const clap_plugin,
    format: LoadedFormat,
    requests: *const clap_audio_port_configuration_request,
    request_count: u32,
) -> bool {
    if format != LoadedFormat::Clap || request_count == 0 || requests.is_null() {
        return true;
    }
    // SAFETY: non-null, and `request_count` entries long per the caller.
    let requests = unsafe { slice::from_raw_parts(requests, request_count as usize) };
    // SAFETY: as the caller's.
    let surround =
        unsafe { super::surround_extension::surround(plugin, "configurable_audio_ports") };
    requests.iter().all(|request| {
        // SAFETY: each entry is one of the caller's well-formed requests.
        unsafe { channel_map(request) }.is_none_or(|map| map_is_offered(map, surround))
    })
}

/// A surround request's channel map; `None` for any other request.
///
/// # Safety
///
/// As [`convert_request`].
unsafe fn channel_map(request: &clap_audio_port_configuration_request) -> Option<&[u8]> {
    // SAFETY: null or NUL-terminated per the caller.
    let surround = unsafe { convert_port_type(request.port_type) } == AudioPortType::Surround;
    (surround && !request.port_details.is_null()).then(|| {
        // SAFETY: a surround request's details are `channel_count` position bytes (caller).
        unsafe {
            slice::from_raw_parts(
                request.port_details as *const u8,
                request.channel_count.min(64) as usize,
            )
        }
    })
}

/// Whether `map` is a speaker set `surround` offers, in its ascending order, of positions
/// CLAP numbers.
fn map_is_offered(map: &[u8], surround: Option<&dyn PluginSurroundExtension>) -> bool {
    super::surround_extension::is_clap_map(map)
        && map.windows(2).all(|pair| pair[0] < pair[1])
        && surround
            .is_some_and(|surround| surround.supports_speakers(SpeakerMask::from_positions(map)))
}

/// The host's requests as the core's; `None` for a null array or a request no plugin can
/// meet.
///
/// # Safety
///
/// `requests` must be null or point to `request_count` requests as CLAP defines them
/// (each `port_type` null or NUL-terminated, each `port_details` null or the struct that
/// type names), valid for the call.
unsafe fn convert_requests(
    requests: *const clap_audio_port_configuration_request,
    request_count: u32,
) -> Option<Vec<AudioPortConfigRequest>> {
    if request_count == 0 {
        return Some(Vec::new());
    }
    if requests.is_null() {
        return None;
    }
    // SAFETY: non-null, and `request_count` entries long per the caller.
    let requests = unsafe { slice::from_raw_parts(requests, request_count as usize) };
    requests
        .iter()
        // SAFETY: each entry is one of the caller's well-formed requests.
        .map(|request| unsafe { convert_request(request) })
        .collect()
}

/// `None` for an ambisonic request in an ordering or normalization CLAP hasn't defined,
/// which no plugin can meet.
///
/// # Safety
///
/// `request.port_type` must be null or NUL-terminated and `request.port_details` null or
/// what CLAP defines for that type: `channel_count` speaker positions for surround, a
/// `clap_ambisonic_config` for ambisonic.
unsafe fn convert_request(
    request: &clap_audio_port_configuration_request,
) -> Option<AudioPortConfigRequest> {
    // SAFETY: null or NUL-terminated per the caller.
    let port_type = unsafe { convert_port_type(request.port_type) };
    // A surround request's details are its channel map: one CLAP_SURROUND_* position
    // (the core's speaker numbering) per channel. Kept as a mask so the request stays Copy.
    // SAFETY: as the caller's.
    let speakers = unsafe { channel_map(request) }
        .map_or_else(SpeakerMask::empty, SpeakerMask::from_positions);
    let ambisonic = if port_type == AudioPortType::Ambisonic && !request.port_details.is_null() {
        // SAFETY: an ambisonic request's details are a `clap_ambisonic_config` (caller).
        let config = unsafe {
            &*(request.port_details as *const clap_sys::ext::ambisonic::clap_ambisonic_config)
        };
        Some(ambisonic_from_clap(config)?)
    } else {
        None
    };
    Some(AudioPortConfigRequest {
        is_input: request.is_input,
        port_index: request.port_index,
        channel_count: request.channel_count,
        port_type,
        speakers,
        ambisonic,
    })
}

/// # Safety
///
/// `port_type` must be null or a NUL-terminated string.
unsafe fn convert_port_type(port_type: *const std::ffi::c_char) -> AudioPortType {
    if port_type.is_null() {
        return AudioPortType::Unspecified;
    }
    // SAFETY: non-null and NUL-terminated per the caller.
    let port_type = unsafe { CStr::from_ptr(port_type) };
    if port_type == CLAP_PORT_MONO {
        AudioPortType::Mono
    } else if port_type == CLAP_PORT_STEREO {
        AudioPortType::Stereo
    } else if port_type == clap_sys::ext::surround::CLAP_PORT_SURROUND {
        AudioPortType::Surround
    } else if port_type == clap_sys::ext::ambisonic::CLAP_PORT_AMBISONIC {
        AudioPortType::Ambisonic
    } else {
        // The port_type string lives only for the callback, so it can't go to plugin code
        // as `Other`: an unknown type is Unspecified, judged by channel_count alone.
        AudioPortType::Unspecified
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use clap_sys::ext::surround::{CLAP_PORT_SURROUND, CLAP_SURROUND_FL, CLAP_SURROUND_FR};

    use super::*;

    fn request(
        channel_count: u32,
        port_type: Option<&'static CStr>,
        port_details: *const std::ffi::c_void,
    ) -> clap_audio_port_configuration_request {
        clap_audio_port_configuration_request {
            is_input: true,
            port_index: 1,
            channel_count,
            port_type: port_type.map_or(ptr::null(), CStr::as_ptr),
            port_details,
        }
    }

    #[test]
    fn host_requests_become_the_cores_with_their_port_types_and_speakers() {
        let positions = [CLAP_SURROUND_FL as u8, CLAP_SURROUND_FR as u8];
        let requests = [
            request(2, Some(CLAP_PORT_STEREO), ptr::null()),
            request(2, Some(CLAP_PORT_SURROUND), positions.as_ptr().cast()),
            request(3, Some(c"com.example.unknown"), ptr::null()),
            request(1, None, ptr::null()),
        ];
        // SAFETY: four well-formed requests; the surround one's details are two positions.
        let converted = unsafe { convert_requests(requests.as_ptr(), 4) }.expect("all valid");

        assert_eq!(converted.len(), 4);
        assert!(converted.iter().all(|r| r.is_input && r.port_index == 1));
        assert_eq!(converted[0].port_type, AudioPortType::Stereo);
        assert_eq!(converted[0].channel_count, 2);
        assert!(converted[0].speakers.is_empty());
        assert_eq!(converted[1].port_type, AudioPortType::Surround);
        assert_eq!(
            converted[1].speakers,
            SpeakerMask::from_positions(&positions)
        );
        // A type the core has no name for is judged by its channel count alone.
        assert_eq!(converted[2].port_type, AudioPortType::Unspecified);
        assert_eq!(converted[2].channel_count, 3);
        assert_eq!(converted[3].port_type, AudioPortType::Unspecified);
    }

    #[test]
    fn no_requests_is_an_empty_list_and_a_missing_array_is_refused() {
        // SAFETY: a zero count reads nothing; a null array is checked.
        unsafe {
            assert_eq!(convert_requests(ptr::null(), 0).map(|r| r.len()), Some(0));
            assert!(convert_requests(ptr::null(), 2).is_none());
        }
    }

    #[test]
    fn an_ambisonic_request_in_an_undefined_ordering_is_refused() {
        use clap_sys::ext::ambisonic::{
            CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_PORT_AMBISONIC, clap_ambisonic_config,
        };
        let config = clap_ambisonic_config {
            ordering: u32::MAX,
            normalization: CLAP_AMBISONIC_NORMALIZATION_SN3D,
        };
        let requests = [request(
            4,
            Some(CLAP_PORT_AMBISONIC),
            (&raw const config).cast(),
        )];
        // SAFETY: one well-formed ambisonic request with its config.
        assert!(unsafe { convert_requests(requests.as_ptr(), 1) }.is_none());
    }

    #[test]
    fn a_clap_hosts_channel_map_is_taken_only_as_a_layout_has_it() {
        use nova_plugin_api::layout::AmbisonicConfig;
        use nova_plugin_api::layout::speaker::*;

        /// Offers 5.1 alone.
        struct FiveOne;
        impl PluginSurroundExtension for FiveOne {
            fn supports_speakers(&self, speakers: SpeakerMask) -> bool {
                speakers.bits() == 0b11_1111
            }
            fn channel_map(&self, _: bool, _: u32) -> Option<&'static [u8]> {
                None
            }
            fn supports_ambisonic(&self, _: AmbisonicConfig) -> bool {
                false
            }
            fn ambisonic_config(&self, _: bool, _: u32) -> Option<AmbisonicConfig> {
                None
            }
        }
        /// Offers any speakers.
        struct Everything;
        impl PluginSurroundExtension for Everything {
            fn supports_speakers(&self, _: SpeakerMask) -> bool {
                true
            }
            fn channel_map(&self, _: bool, _: u32) -> Option<&'static [u8]> {
                None
            }
            fn supports_ambisonic(&self, _: AmbisonicConfig) -> bool {
                false
            }
            fn ambisonic_config(&self, _: bool, _: u32) -> Option<AmbisonicConfig> {
                None
            }
        }
        let five_one = [
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LOW_FREQUENCY,
            BACK_LEFT,
            BACK_RIGHT,
        ];
        assert!(map_is_offered(&five_one, Some(&FiveOne)));
        // The same speakers in another order: the plugin couldn't report that map back.
        let mut reordered = five_one;
        reordered.swap(0, 2);
        assert!(!map_is_offered(&reordered, Some(&FiveOne)));
        // Speakers no layout has (a discrete layout would take them, but has no map).
        let sides = [
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LOW_FREQUENCY,
            SIDE_LEFT,
            SIDE_RIGHT,
        ];
        assert!(!map_is_offered(&sides, Some(&FiveOne)));
        // A plugin without the surround extension offers no map.
        assert!(!map_is_offered(&five_one, None));
        // CLAP numbers no wide pair: 20 and 21 mean nothing from a CLAP host.
        assert!(!map_is_offered(
            &[FRONT_LEFT, FRONT_RIGHT, WIDE_LEFT, WIDE_RIGHT],
            Some(&Everything)
        ));
        assert!(map_is_offered(&five_one, Some(&Everything)));
    }
}
