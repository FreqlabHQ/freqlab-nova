//! What Nova Gain's CLAP host tests share.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(dead_code, reason = "each test binary uses part of this")]

use nova::plugin::testing::ClapTestHost;

/// Nova Gain through its CLAP entry, active at 48 kHz.
pub(crate) fn host(max_block: u32) -> ClapTestHost {
    nova::test_host!(nova_gain, max_block)
}

pub(crate) fn ones(frames: usize) -> Vec<Vec<f32>> {
    vec![vec![1.0; frames]; 2]
}

/// Host value for a gain in dB (continuous parameters use 0..1 on the host side).
pub(crate) fn gain(db: f64) -> f64 {
    (db + 60.0) / 72.0
}

/// Runs `blocks` blocks of ones so the gain smoother settles, returns the last sample.
pub(crate) fn settle(host: &mut ClapTestHost, blocks: usize) -> f32 {
    let mut last = 0.0;
    for _ in 0..blocks {
        last = *host.process(256, &ones(256), &[], None).audio[0]
            .last()
            .unwrap();
    }
    last
}
