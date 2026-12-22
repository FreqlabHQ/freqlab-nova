//! `nova_fuzz::midi_ump` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::midi_ump(data));
