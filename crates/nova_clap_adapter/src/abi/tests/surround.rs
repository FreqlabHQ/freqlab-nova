//! Surround ports as CLAP hosts see them.

use std::ptr;

use clap_sys::ext::audio_ports::{
    CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_plugin_audio_ports,
};
use clap_sys::ext::surround::{CLAP_EXT_SURROUND, clap_plugin_surround};
use nova_plugin_api::layout::SpeakerMask;

use super::handle;
use crate::abi::test_support::{
    Behaviour, NineOneSixOutput, create_initialized, extension, plugin,
};

/// A CLAP host can't be told the wide pair, so a 9.1.6 port is 16 channels with no type and
/// no map, and no CLAP mask names it.
#[test]
fn a_port_with_the_wide_pair_is_its_channel_count_alone() {
    let (registration, _log) = plugin(Behaviour {
        nine_one_six_output: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let ports = extension::<clap_plugin_audio_ports>(&instance, CLAP_EXT_AUDIO_PORTS)
        .expect("audio ports offered");
    let surround =
        extension::<clap_plugin_surround>(&instance, CLAP_EXT_SURROUND).expect("surround offered");

    // SAFETY: zero is a value of every field (a null type).
    let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
    // SAFETY: the instance's own plugin and the test's port info.
    assert!(unsafe { ports.get.expect("get")(handle(&instance), 0, false, &mut info) });
    assert_eq!(info.channel_count, 16);
    assert!(info.port_type.is_null(), "no surround type");

    let mut map = [0u8; 16];
    // SAFETY: the instance's own plugin and a 16-byte map.
    let written = unsafe {
        surround.get_channel_map.expect("get_channel_map")(
            handle(&instance),
            false,
            0,
            map.as_mut_ptr(),
            16,
        )
    };
    assert_eq!(written, 0);

    let mask = SpeakerMask::from_positions(&NineOneSixOutput::MAP);
    // SAFETY: the instance's own plugin.
    let supported = unsafe {
        surround
            .is_channel_mask_supported
            .expect("is_channel_mask_supported")(handle(&instance), mask.bits())
    };
    assert!(!supported, "bits 20 and 21 aren't CLAP positions");
}
