//! Nova Synth from a host that offers MIDI 2.0 (the CLAP MIDI2 note dialect): 16-bit
//! velocity, 32-bit channel bend on an MPE member channel and per-note pitch bend reach
//! the voices through Nova's processor.

use nova::plugin::testing::clap_sys::ext::note_ports::{
    CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI2,
};
use nova::plugin::testing::{self, ClapTestHost, TestEvent, TestOutput};
use nova_synth::nova_generated::param;

fn host() -> ClapTestHost {
    let mut host = nova::test_host!(nova_synth, inactive);
    host.set_note_dialects(
        CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI2,
    );
    host.activate(48_000.0, 1, 8192);
    host
}

fn crossings(output: &TestOutput) -> usize {
    let left = &output.audio[0][output.audio[0].len() / 2..];
    left.windows(2)
        .filter(|pair| (pair[0] < 0.0) != (pair[1] < 0.0))
        .count()
}

/// The left channel's peak.
fn peak(output: &TestOutput) -> f32 {
    testing::peak(&output.audio[0])
}

/// A sine note, key 57 on member channel 2, played by a MIDI 2.0 note on with `velocity`
/// (16 bits), after `before` packets.
fn play(velocity: u32, before: &[[u32; 2]]) -> TestOutput {
    let mut host = host();
    let mut events = vec![
        TestEvent::param(0, param::WAVE, 0.0),
        TestEvent::param(0, param::CUTOFF, 1.0),
    ];
    events.extend(before.iter().map(|&[w0, w1]| TestEvent::Midi2 {
        time: 0,
        data: [w0, w1, 0, 0],
    }));
    events.push(TestEvent::Midi2 {
        time: 0,
        data: [0x4091_3900, velocity << 16, 0, 0],
    });
    host.process(8192, &[], &events, None)
}

#[test]
fn midi2_notes_play_with_their_velocity() {
    let loud = play(0xffff, &[]);
    let soft = play(0x2000, &[]);
    assert!(peak(&loud) > 0.01, "a MIDI 2.0 note on plays");
    assert!(
        peak(&soft) < peak(&loud),
        "{} vs {}",
        peak(&soft),
        peak(&loud)
    );
}

#[test]
fn midi2_bends_move_the_note() {
    let plain = crossings(&play(0xffff, &[]));
    // A quarter up of the member channel's 48-semitone range: an octave.
    let bent = crossings(&play(0xffff, &[[0x40e1_0000, 0xa000_0000]]));
    assert!(bent.abs_diff(plain * 2) <= 2, "{plain} -> {bent}");
    // Per-note pitch bend after the note on: a quarter up is +12 semitones on that key.
    let mut synth = host();
    let events = [
        TestEvent::param(0, param::WAVE, 0.0),
        TestEvent::param(0, param::CUTOFF, 1.0),
        TestEvent::Midi2 {
            time: 0,
            data: [0x4091_3900, 0xffff_0000, 0, 0],
        },
        TestEvent::Midi2 {
            time: 0,
            data: [0x4061_3900, 0xa000_0000, 0, 0],
        },
    ];
    let per_note = crossings(&synth.process(8192, &[], &events, None));
    assert!(per_note.abs_diff(plain * 2) <= 2, "{plain} -> {per_note}");
    // Aimed at another key: no change.
    let mut synth = host();
    let events = [
        TestEvent::param(0, param::WAVE, 0.0),
        TestEvent::param(0, param::CUTOFF, 1.0),
        TestEvent::Midi2 {
            time: 0,
            data: [0x4091_3900, 0xffff_0000, 0, 0],
        },
        TestEvent::Midi2 {
            time: 0,
            data: [0x4061_4000, 0xa000_0000, 0, 0],
        },
    ];
    let other = crossings(&synth.process(8192, &[], &events, None));
    assert!(other.abs_diff(plain) <= 2, "{plain} vs {other}");
}

#[test]
fn a_pitch_7_9_attribute_tunes_its_note() {
    let plain = crossings(&play(0xffff, &[]));
    // Key 57 with a pitch 7.9 attribute of note 69: it sounds an octave up.
    let mut synth = host();
    let events = [
        TestEvent::param(0, param::WAVE, 0.0),
        TestEvent::param(0, param::CUTOFF, 1.0),
        TestEvent::Midi2 {
            time: 0,
            // Attribute type 3 (pitch 7.9) in byte 4; 69 << 9 in the low 16 bits.
            data: [0x4091_3903, 0xffff_0000 | (69 << 9), 0, 0],
        },
    ];
    let pitched = crossings(&synth.process(8192, &[], &events, None));
    assert!(pitched.abs_diff(plain * 2) <= 2, "{plain} -> {pitched}");
}
