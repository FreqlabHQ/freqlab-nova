//! `clap.state-context`: what the host loads a state for reaches the plugin.

use std::ptr;

use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::ext::state_context::{
    CLAP_EXT_STATE_CONTEXT, CLAP_STATE_CONTEXT_FOR_DUPLICATE, CLAP_STATE_CONTEXT_FOR_PRESET,
    CLAP_STATE_CONTEXT_FOR_PROJECT, clap_plugin_state_context,
};
use clap_sys::stream::{clap_istream, clap_ostream};

use super::handle;
use crate::abi::test_support::{Behaviour, create_initialized, extension, plugin};

/// A stream that reads `[7, 8]` once, then reports its end.
fn two_byte_stream(read_yet: &mut bool) -> clap_istream {
    unsafe extern "C" fn read(
        stream: *const clap_istream,
        buffer: *mut std::ffi::c_void,
        size: u64,
    ) -> i64 {
        // SAFETY: `ctx` is the test's flag, alive for the stream's use.
        let read_yet = unsafe { &mut *(*stream).ctx.cast::<bool>() };
        if *read_yet || size < 2 {
            return 0;
        }
        *read_yet = true;
        // SAFETY: the adapter's buffer has room for `size` bytes.
        unsafe { ptr::copy_nonoverlapping([7_u8, 8].as_ptr(), buffer.cast::<u8>(), 2) };
        2
    }
    clap_istream {
        ctx: ptr::from_mut(read_yet).cast(),
        read: Some(read),
    }
}

#[test]
fn a_preset_load_reaches_the_plugin_as_one_and_a_plain_load_as_before() {
    let (registration, log) = plugin(Behaviour {
        with_state: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let context = extension::<clap_plugin_state_context>(&instance, CLAP_EXT_STATE_CONTEXT)
        .expect("state-context is offered with state");
    let load = context.load.expect("load");
    let state_load = extension::<clap_plugin_state>(&instance, CLAP_EXT_STATE)
        .and_then(|state| state.load)
        .expect("state");

    for context_type in [
        CLAP_STATE_CONTEXT_FOR_PRESET,
        CLAP_STATE_CONTEXT_FOR_DUPLICATE,
        CLAP_STATE_CONTEXT_FOR_PROJECT,
    ] {
        let mut read_yet = false;
        let stream = two_byte_stream(&mut read_yet);
        // SAFETY: the instance's own plugin and a complete stream.
        assert!(unsafe { load(handle(&instance), &stream, context_type) });
    }
    let mut read_yet = false;
    let stream = two_byte_stream(&mut read_yet);
    // SAFETY: as above.
    assert!(unsafe { state_load(handle(&instance), &stream) });

    assert_eq!(
        log.calls(),
        [
            "restore state [7, 8] as Some(Preset)",
            "restore state [7, 8] as Some(Project)",
            "restore state [7, 8] as Some(Project)",
            "restore state [7, 8]",
        ]
    );
}

#[test]
fn a_context_save_writes_the_plain_state() {
    unsafe extern "C" fn write(
        stream: *const clap_ostream,
        buffer: *const std::ffi::c_void,
        size: u64,
    ) -> i64 {
        // SAFETY: `ctx` is the test's byte vector; `buffer` holds `size` bytes.
        unsafe {
            let bytes = &mut *(*stream).ctx.cast::<Vec<u8>>();
            bytes.extend_from_slice(std::slice::from_raw_parts(
                buffer.cast::<u8>(),
                size as usize,
            ));
        }
        size as i64
    }
    let (registration, log) = plugin(Behaviour {
        with_state: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let save = extension::<clap_plugin_state_context>(&instance, CLAP_EXT_STATE_CONTEXT)
        .and_then(|context| context.save)
        .expect("state-context");
    let mut written: Vec<u8> = Vec::new();
    let stream = clap_ostream {
        ctx: ptr::from_mut(&mut written).cast(),
        write: Some(write),
    };
    // SAFETY: the instance's own plugin and a complete stream.
    assert!(unsafe { save(handle(&instance), &stream, CLAP_STATE_CONTEXT_FOR_PRESET) });
    assert_eq!(written, [1, 2, 3]);
    assert_eq!(log.calls(), ["save state"]);
}

#[test]
fn a_plugin_without_state_offers_no_state_context() {
    let (registration, _log) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    assert!(extension::<clap_plugin_state_context>(&instance, CLAP_EXT_STATE_CONTEXT).is_none());
}
