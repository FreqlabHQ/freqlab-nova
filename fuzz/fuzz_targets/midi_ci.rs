//! `nova_fuzz::midi_ci` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::midi_ci(data));
