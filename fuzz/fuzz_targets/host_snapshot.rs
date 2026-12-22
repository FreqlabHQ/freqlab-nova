//! `nova_fuzz::host_snapshot` under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nova_fuzz::host_snapshot(data));
