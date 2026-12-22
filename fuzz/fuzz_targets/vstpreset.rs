//! `nova_fuzz::vstpreset` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::vstpreset(data));
