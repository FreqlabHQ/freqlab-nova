//! `nova_fuzz::osc_pattern` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::osc_pattern(data));
