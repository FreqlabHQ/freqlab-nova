//! `Thumbnail` keeps every bucket's extremes and zooms.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use nova_audio_io::{AudioFile, Thumbnail, WavFormat, write_wav};

mod common;

use common::scratch;

#[test]
fn thumbnails_keep_extremes_and_zoom() {
    let frames = 10_000;
    let mut left = vec![0.0_f32; frames];
    left[1234] = 0.9;
    left[8765] = -0.7;
    left[5000] = f32::NAN; // ignored
    let right: Vec<f32> = (0..frames).map(|n| n as f32 / frames as f32).collect();
    let thumb = Thumbnail::from_channels(&[left.clone(), right.clone()], 48_000, 256);
    assert_eq!(thumb.buckets(0).len(), frames.div_ceil(256));
    assert_eq!(thumb.buckets(0)[1234 / 256], (0.0, 0.9));
    assert_eq!(thumb.buckets(0)[5000 / 256], (0.0, 0.0));

    // The whole file in 4 columns: the peaks land in columns 0 and 3.
    let view = thumb.view(0, 0, frames as u64, 4);
    assert_eq!(view[0], (0.0, 0.9));
    assert_eq!(view[3], (-0.7, 0.0));
    // Zoomed in past a bucket per column: each column shows its bucket.
    let close = thumb.view(1, 0, 256, 8);
    assert!(close.iter().all(|column| *column == thumb.buckets(1)[0]));
    // Past the end: empty columns.
    assert_eq!(thumb.view(0, 20_000, 30_000, 2), vec![(0.0, 0.0); 2]);

    // From a file: the same buckets.
    let path = scratch("thumb.wav");
    let file = AudioFile {
        channels: vec![
            left.iter()
                .map(|x| if x.is_nan() { 0.0 } else { *x })
                .collect(),
            right,
        ],
        sample_rate: 48_000,
    };
    write_wav(&path, &file, WavFormat::Float32).unwrap();
    let streamed = Thumbnail::from_file(&path, 256).unwrap();
    assert_eq!(streamed.frames(), frames as u64);
    assert_eq!(streamed.buckets(0), thumb.buckets(0));
    assert_eq!(streamed.buckets(1), thumb.buckets(1));
}
