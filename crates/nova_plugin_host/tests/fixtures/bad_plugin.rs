//! A CLAP plugin that misbehaves on purpose, for the scanner tests. Compiled by the tests
//! with rustc and one `--cfg`: `crash` aborts in `clap_entry.init`, `hang` never returns
//! from it, `no_entry` exports no `clap_entry`, `bad_version` claims CLAP 0.9, `good`
//! offers a factory with no plugins.

#![allow(
    non_upper_case_globals,
    unexpected_cfgs,
    dead_code,
    reason = "CLAP names the entry symbol, and each `--cfg` the tests pass leaves part of the file out"
)]

use std::ffi::c_char;

#[repr(C)]
pub struct Version {
    major: u32,
    minor: u32,
    revision: u32,
}

#[repr(C)]
pub struct Entry {
    version: Version,
    init: extern "C" fn(*const c_char) -> bool,
    deinit: extern "C" fn(),
    get_factory: extern "C" fn(*const c_char) -> *const Factory,
}

#[repr(C)]
pub struct Factory {
    count: extern "C" fn(*const Factory) -> u32,
    descriptor: extern "C" fn(*const Factory, u32) -> *const u8,
    create: extern "C" fn(*const Factory, *const u8, *const c_char) -> *const u8,
}

extern "C" fn init(_path: *const c_char) -> bool {
    if cfg!(crash) {
        std::process::abort();
    }
    if cfg!(hang) {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    true
}

extern "C" fn deinit() {}

extern "C" fn count(_: *const Factory) -> u32 {
    0
}

extern "C" fn descriptor(_: *const Factory, _: u32) -> *const u8 {
    std::ptr::null()
}

extern "C" fn create(_: *const Factory, _: *const u8, _: *const c_char) -> *const u8 {
    std::ptr::null()
}

static FACTORY: Factory = Factory {
    count,
    descriptor,
    create,
};

extern "C" fn get_factory(_id: *const c_char) -> *const Factory {
    &FACTORY
}

#[cfg(not(no_entry))]
#[no_mangle]
pub static clap_entry: Entry = Entry {
    version: Version {
        major: if cfg!(bad_version) { 0 } else { 1 },
        minor: if cfg!(bad_version) { 9 } else { 2 },
        revision: 0,
    },
    init,
    deinit,
    get_factory,
};

#[cfg(no_entry)]
#[no_mangle]
pub extern "C" fn not_a_clap_entry() {}
