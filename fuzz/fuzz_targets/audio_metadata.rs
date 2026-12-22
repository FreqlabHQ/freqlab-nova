//! `nova_fuzz::audio_metadata` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::audio_metadata(data));
