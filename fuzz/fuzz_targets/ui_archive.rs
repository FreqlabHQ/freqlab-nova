//! `nova_fuzz::ui_archive` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::ui_archive(data));
