//! Whole-file decoding (`nova_fuzz::audio_load`).
//!
//! `nova_audio_io` catches the panics of the decoders it wraps and returns an error.
//! libfuzzer-sys's panic hook aborts before anything can be caught, so the default hook
//! replaces it here. Nothing is hidden by that: a panic that leaves the target still
//! aborts the run, and the target runs Nova's own readers a second time with no guard
//! around them.
#![no_main]

libfuzzer_sys::fuzz_target!(
    init: {
        let _ = std::panic::take_hook();
    },
    |data: &[u8]| nova_fuzz::audio_load(data)
);
