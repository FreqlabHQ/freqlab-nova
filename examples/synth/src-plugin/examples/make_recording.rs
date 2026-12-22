//! Plays a short chord progression through the synth and writes a browser-mode recording
//! (`src-gui/public/recordings/demo.json`), with the audio as WAV beside it.
//!
//! cargo run --release -p nova_synth --example make_recording

use nova::plugin::audio_io::{AudioFile, WavFormat, write_wav};
use nova::plugin::offline::{OfflineRunner, TimedEvent};
use nova::prelude::{Event, EventKind};
use nova_synth::{NovaSynth, nova_generated::PLUGIN};

const SR: f64 = 48_000.0;
const SECONDS: f64 = 8.0;
/// 120 BPM sixteenths: four bars fill the eight seconds.
const STEP: f64 = 60.0 / 120.0 / 4.0;

fn note(sample: u64, key: u8, on: bool) -> TimedEvent {
    let event = if on {
        Event {
            time: 0,
            kind: EventKind::NoteOn {
                key,
                channel: 0,
                velocity: 0.8,
                note_id: -1,
                port: 0,
            },
        }
    } else {
        Event {
            time: 0,
            kind: EventKind::NoteOff {
                key: Some(key),
                channel: Some(0),
                velocity: 0.0,
                note_id: -1,
                port: 0,
            },
        }
    };
    TimedEvent::Note { sample, event }
}

#[expect(
    clippy::print_stdout,
    reason = "a command-line example: it says what it wrote"
)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let gui = concat!(env!("CARGO_MANIFEST_DIR"), "/../src-gui/public/recordings");
    std::fs::create_dir_all(gui)?;
    let mut runner = OfflineRunner::<NovaSynth>::new(&PLUGIN, SR, 256, 2);
    for (key, value) in [
        ("wave", 1.0),
        ("cutoff", 1_800.0),
        ("resonance", 0.35),
        ("release", 350.0),
    ] {
        runner.set_param(key, value);
    }
    // i - vi - IV - V in C, one bar each: a held chord plus a sixteenth arpeggio on top.
    let chords: [[u8; 3]; 4] = [[48, 52, 55], [45, 48, 52], [41, 45, 48], [43, 47, 50]];
    let bar = (SR * STEP * 16.0) as u64;
    let step = (SR * STEP) as u64;
    let mut events = Vec::new();
    for (index, chord) in chords.iter().enumerate() {
        let start = index as u64 * bar;
        for &key in chord {
            events.push(note(start, key, true));
            events.push(note(start + bar - step / 2, key, false));
        }
        for i in 0..16u64 {
            let key = chord[(i % 3) as usize] + 24 + if i % 6 >= 3 { 12 } else { 0 };
            events.push(note(start + i * step, key, true));
            events.push(note(start + i * step + step / 2, key, false));
        }
    }
    // Open the filter over the second half.
    let half = (SR * SECONDS / 2.0) as u64;
    for i in 0..20u64 {
        events.push(TimedEvent::Param {
            sample: half + i * 4_800,
            key: "cutoff".into(),
            value: 1_800.0 + i as f64 * 300.0,
        });
    }
    let silence = vec![vec![0.0; (SR * SECONDS) as usize]; 2];
    let (output, recording) = runner.render(&silence, &events, true);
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
