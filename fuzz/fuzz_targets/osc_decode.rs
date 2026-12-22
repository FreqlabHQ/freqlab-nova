//! `nova_fuzz::osc_decode` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::osc_decode(data));
