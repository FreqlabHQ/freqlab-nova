//! Renders test material through the delay and writes a browser-mode recording
//! (`src-gui/public/recordings/demo.json`), with the audio as WAV beside it.
//!
//! cargo run --release -p nova_space_delay --example make_recording

use nova::plugin::audio_io::{AudioFile, WavFormat, write_wav};
use nova::plugin::offline::{OfflineRunner, TimedEvent};
use nova_space_delay::{SpaceDelay, nova_generated::PLUGIN};

const SR: f64 = 48_000.0;
const SECONDS: f64 = 4.0;

/// A small deterministic noise source, so the recording is reproducible.
struct Noise(u32);
impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// 120 BPM: kick on beats, snare on 2 and 4, hats on eighths, a plucked note on offbeats.
fn test_material() -> Vec<f32> {
    let total = (SR * SECONDS) as usize;
    let beat = (SR * 0.5) as usize;
    let mut noise = Noise(0x1234_5678);
    let notes = [220.0_f32, 261.63, 329.63, 392.0];
    (0..total)
        .map(|i| {
            let in_beat = i % beat;
            let t = in_beat as f32 / SR as f32;
            let beat_index = i / beat;
            let kick = (std::f32::consts::TAU * (50.0 + 90.0 * (-t * 30.0).exp()) * t).sin()
                * (-t * 9.0).exp()
                * 0.8;
            let snare = if beat_index % 2 == 1 {
                noise.next() * (-t * 22.0).exp() * 0.35
            } else {
                0.0
            };
            let in_eighth = i % (beat / 2);
            let hat = noise.next() * (-(in_eighth as f32 / SR as f32) * 90.0).exp() * 0.12;
            let pluck = if in_beat >= beat / 2 {
                let tp = (in_beat - beat / 2) as f32 / SR as f32;
                let f = notes[beat_index % notes.len()];
                (std::f32::consts::TAU * f * tp).sin() * (-tp * 6.0).exp() * 0.3
            } else {
                0.0
            };
            (kick + snare + hat + pluck).clamp(-1.0, 1.0)
        })
        .collect()
}

#[expect(
    clippy::print_stdout,
    reason = "a command-line example: it says what it wrote"
)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let gui = concat!(env!("CARGO_MANIFEST_DIR"), "/../src-gui/public/recordings");
    std::fs::create_dir_all(gui)?;
    let mono = test_material();
    let input = vec![mono.clone(), mono];
    let mut runner = OfflineRunner::<SpaceDelay>::new(&PLUGIN, SR, 256, 2);
    for (key, value) in [
        ("time", 375.0),
        ("feedback", 0.6),
        ("mix", 0.4),
        ("spread", 0.8),
    ] {
        runner.set_param(key, value);
    }
    let half = (SR * SECONDS / 2.0) as u64;
    let events = [
        TimedEvent::Param {
            sample: half,
            key: "damping".into(),
            value: 2_500.0,
        },
        TimedEvent::Param {
            sample: half,
            key: "drift".into(),
            value: 0.7,
        },
    ];
    let (output, recording) = runner.render(&input, &events, true);
    let recording = recording.ok_or("the runner returns a recording when asked for one")?;
    let json = serde_json::to_string(&recording)?;
    std::fs::write(format!("{gui}/demo.json"), &json)?;
    let audio = AudioFile {
        channels: output,
        sample_rate: SR as u32,
    };
    write_wav(format!("{gui}/demo.wav"), &audio, WavFormat::Float32)?;
    println!(
        "wrote {gui}/demo.json ({} frames, {} KB) and demo.wav",
        recording.frames.len(),
        json.len() / 1024
    );
    Ok(())
}
