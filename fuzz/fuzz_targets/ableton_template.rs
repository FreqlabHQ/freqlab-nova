//! `nova_fuzz::ableton_template` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::ableton_template(data));
