//! Note names, with key switches named on the keys they select.

use std::ffi::CStr;
use std::ptr;

use clap_sys::ext::note_name::{CLAP_EXT_NOTE_NAME, clap_note_name, clap_plugin_note_name};

use super::handle;
use crate::abi::test_support::{Behaviour, KEYSWITCHES, create_initialized, extension, plugin};

#[test]
fn key_switches_reach_the_host_as_note_names() {
    let (registration, _log) = plugin(Behaviour {
        with_keyswitches: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let note_name = extension::<clap_plugin_note_name>(&instance, CLAP_EXT_NOTE_NAME)
        .expect("offered for key switches");
    // SAFETY: the instance's own plugin.
    let count = unsafe { note_name.count.expect("count")(handle(&instance)) };
    assert_eq!(count, 2, "one name per key of the switch's range");

    let mut names = Vec::new();
    for index in 0..count {
        // SAFETY: `clap_note_name` is plain data, valid zeroed.
        let mut name: clap_note_name = unsafe { std::mem::zeroed() };
        // SAFETY: the instance's own plugin and a writable note name.
        assert!(unsafe { note_name.get.expect("get")(handle(&instance), index, &mut name) });
        // SAFETY: the adapter NUL-terminates the name.
        let text = unsafe { CStr::from_ptr(name.name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        names.push((text, name.key, name.port, name.channel));
    }
    let switch = KEYSWITCHES[0].name.to_owned();
    assert_eq!(names, [(switch.clone(), 12, -1, -1), (switch, 13, -1, -1)]);
}

#[test]
fn a_plugin_without_names_or_key_switches_offers_no_note_names() {
    let (registration, _log) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    assert!(extension::<clap_plugin_note_name>(&instance, CLAP_EXT_NOTE_NAME).is_none());
}
