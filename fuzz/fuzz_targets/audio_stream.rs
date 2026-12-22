//! Chunked decoding and seeking (`nova_fuzz::audio_stream`).
//!
//! The default panic hook replaces libfuzzer-sys's aborting one for the same reason as in
//! `audio_load`: the decoders' panics are caught and returned as errors.
#![no_main]

libfuzzer_sys::fuzz_target!(
    init: {
        let _ = std::panic::take_hook();
    },
    |data: &[u8]| nova_fuzz::audio_stream(data)
);
