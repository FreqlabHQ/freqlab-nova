//! CoreAudio streams on this Mac's own devices. They change no device's rate (each opens at
//! the device's current one) and play silence, but they do open hardware, so they run only
//! with `NOVA_AUDIO_DEVICE_TESTS=1`:
//!
//! ```sh
//! NOVA_AUDIO_DEVICE_TESTS=1 cargo test -p nova_audio_device --test coreaudio_hardware
//! ```
//!
//! The loopback test needs a loopback driver (BlackHole 2ch, or Rogue Amoeba's Loopback):
//! it plays a tone into the driver's output and reads it back from its input.
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nova_audio_device::{
    AudioApi, DeviceInfo, DuplexBlock, DuplexCallback, ShareMode, StreamConfig, StreamInfo,
    backend, downcast_callback,
};

fn enabled() -> bool {
    std::env::var_os("NOVA_AUDIO_DEVICE_TESTS").is_some_and(|value| value == "1")
}

#[expect(
    clippy::unwrap_used,
    reason = "test support: a Mac that can't list its devices fails the test"
)]
fn devices() -> Vec<DeviceInfo> {
    backend(AudioApi::CoreAudio).unwrap().devices().unwrap()
}

/// Counts blocks, and plays a tone while keeping the loudest input seen.
#[derive(Default)]
struct Probe {
    prepared: Option<StreamInfo>,
    blocks: Arc<AtomicU64>,
    tone: bool,
    phase: f32,
    loudest_input: f32,
}

impl DuplexCallback for Probe {
    fn prepare(&mut self, info: &StreamInfo) {
        self.prepared = Some(info.clone());
    }

    fn process(&mut self, block: DuplexBlock<'_>) {
        self.blocks.fetch_add(1, Ordering::Relaxed);
        for channel in block.input {
            for sample in &channel[..block.frames] {
                self.loudest_input = self.loudest_input.max(sample.abs());
            }
        }
        if self.tone {
            let rate = self
                .prepared
                .as_ref()
                .map_or(48_000, |info| info.sample_rate) as f32;
            for frame in 0..block.frames {
                let sample = 0.25 * (self.phase * std::f32::consts::TAU).sin();
                self.phase = (self.phase + 440.0 / rate).fract();
                for channel in block.output.iter_mut() {
                    channel[frame] = sample;
                }
            }
        }
    }
}

fn config(input: Option<&DeviceInfo>, output: Option<&DeviceInfo>) -> StreamConfig {
    let rate = output
        .or(input)
        .map_or(48_000, |device| device.current_sample_rate);
    let mut config = StreamConfig::new(rate, 256);
    config.input_device = input.map(|device| device.id.clone());
    config.output_device = output.map(|device| device.id.clone());
    config.input_channels = input.map_or(0, |device| device.input_channels.min(2));
    config.output_channels = output.map_or(0, |device| device.output_channels.min(2));
    config.share_mode = ShareMode::Shared;
    config
}

#[test]
fn an_output_stream_runs_and_closes() {
    if !enabled() {
        return;
    }
    let devices = devices();
    let Some(output) = devices.iter().find(|device| device.is_default_output) else {
        return;
    };
    let blocks = Arc::new(AtomicU64::new(0));
    let probe = Box::new(Probe {
        blocks: blocks.clone(),
        ..Probe::default()
    });
    let stream = backend(AudioApi::CoreAudio)
        .unwrap()
        .open(&config(None, Some(output)), probe, Arc::new(|_| {}))
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(
        stream.info().output_device.as_deref(),
        Some(output.id.as_str())
    );
    assert_eq!(stream.info().sample_rate, output.current_sample_rate);
    std::thread::sleep(Duration::from_millis(300));
    let probe = downcast_callback::<Probe>(stream.close()).unwrap();
    assert!(probe.prepared.is_some());
    assert!(blocks.load(Ordering::Relaxed) > 5, "no blocks");
}

#[test]
fn separate_input_and_output_devices_run_in_one_callback() {
    if !enabled() {
        return;
    }
    let devices = devices();
    let output = devices.iter().find(|device| device.output_channels > 0);
    let input = devices
        .iter()
        .find(|device| device.input_channels > 0 && Some(&device.id) != output.map(|o| &o.id));
    let (Some(input), Some(output)) = (input, output) else {
        return;
    };
    if input.current_sample_rate != output.current_sample_rate {
        return;
    }
    let blocks = Arc::new(AtomicU64::new(0));
    let stream = backend(AudioApi::CoreAudio)
        .unwrap()
        .open(
            &config(Some(input), Some(output)),
            Box::new(Probe {
                blocks: blocks.clone(),
                ..Probe::default()
            }),
            Arc::new(|_| {}),
        )
        .map_err(|(error, _)| error)
        .unwrap();
    assert!(stream.info().joined_devices);
    assert!(stream.info().input_channels > 0);
    std::thread::sleep(Duration::from_millis(300));
    drop(stream.close());
    assert!(blocks.load(Ordering::Relaxed) > 5);
}

#[test]
fn a_tone_comes_back_through_a_loopback_driver() {
    if !enabled() {
        return;
    }
    let devices = devices();
    let Some(loopback) = devices.iter().find(|device| {
        let name = device.name.to_lowercase();
        (name.contains("blackhole") || name.contains("loopback"))
            && device.input_channels > 0
            && device.output_channels > 0
    }) else {
        eprintln!("no loopback driver (BlackHole or Loopback): skipped");
        return;
    };
    let stream = backend(AudioApi::CoreAudio)
        .unwrap()
        .open(
            &config(Some(loopback), Some(loopback)),
            Box::new(Probe {
                tone: true,
                ..Probe::default()
            }),
            Arc::new(|_| {}),
        )
        .map_err(|(error, _)| error)
        .unwrap();
    assert!(!stream.info().joined_devices);
    std::thread::sleep(Duration::from_millis(500));
    let probe = downcast_callback::<Probe>(stream.close()).unwrap();
    assert!(
        probe.loudest_input > 0.2,
        "the tone didn't come back ({})",
        probe.loudest_input
    );
}
