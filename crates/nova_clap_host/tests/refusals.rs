//! What the test host makes of a plugin's refusals, and of output it can't keep: a
//! parameter whose `get_info` is refused has no flags, and a SysEx message too long to keep
//! is refused rather than reported empty.
//!
//! The fixture has one parameter, whose info it refuses, and sends one SysEx message too
//! long for the host and one short one from every block.

#![allow(
    clippy::unwrap_used,
    reason = "the fixture fails by panicking, as the tests calling it do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

mod common;

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI_SYSEX, clap_event_header, clap_event_midi_sysex,
};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use common::Static;

static DESCRIPTOR: Static<clap_plugin_descriptor> = Static(common::descriptor(
    c"com.freqlab.test.refusals",
    c"Refusals",
));

static PLUGIN: Static<clap_plugin> = Static(clap_plugin {
    desc: &DESCRIPTOR.0,
    process: Some(process),
    get_extension: Some(get_extension),
    ..common::ACCEPTING
});

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(param_count),
    get_info: Some(param_get_info),
    get_value: None,
    value_to_text: None,
    text_to_value: None,
    flush: None,
};

/// SysEx messages the host refused.
static REFUSED_SYSEX: AtomicU32 = AtomicU32::new(0);

/// Longer than the test host keeps.
static LONG_SYSEX: [u8; 64 * 1024] = [0; 64 * 1024];
static SHORT_SYSEX: [u8; 3] = [0xf0, 1, 0xf7];

unsafe extern "C" fn get_extension(
    _plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_PARAMS {
        &PARAMS as *const clap_plugin_params as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn param_count(_plugin: *const clap_plugin) -> u32 {
    1
}

/// Refuses, leaving `info` as the host passed it.
unsafe extern "C" fn param_get_info(
    _plugin: *const clap_plugin,
    _index: u32,
    _info: *mut clap_param_info,
) -> bool {
    false
}

unsafe extern "C" fn process(
    _plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    let out = unsafe { &*(*process).out_events };
    for bytes in [&LONG_SYSEX[..], &SHORT_SYSEX[..]] {
        let event = clap_event_midi_sysex {
            header: clap_event_header {
                size: size_of::<clap_event_midi_sysex>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: CLAP_EVENT_MIDI_SYSEX,
                flags: 0,
            },
            port_index: 0,
            buffer: bytes.as_ptr(),
            size: bytes.len() as u32,
        };
        if !unsafe { (out.try_push.unwrap())(out, &event.header) } {
            REFUSED_SYSEX.fetch_add(1, SeqCst);
        }
    }
    CLAP_PROCESS_CONTINUE
}

#[test]
fn a_parameter_whose_info_is_refused_has_no_flags() {
    let host = common::host(&PLUGIN.0, |_| {});
    // The host's zeroed info has ID 0: a refusal read as an answer would find it.
    assert_eq!(host.param_flags(0), None);
    assert_eq!(host.param_info(0), None);
}

#[test]
fn a_sysex_message_too_long_to_keep_is_refused_not_reported_empty() {
    let mut host = common::host(&PLUGIN.0, |_| {});
    host.activate(48_000.0, 1, 64);
    let out = host.process(64, &[vec![0.0; 64], vec![0.0; 64]], &[], None);
    assert_eq!(out.sysex, [(0, SHORT_SYSEX.to_vec())]);
    assert_eq!(REFUSED_SYSEX.load(SeqCst), 1);
}
