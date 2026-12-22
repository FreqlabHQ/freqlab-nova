//! `nova_fuzz::audio_encode` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::audio_encode(data));
