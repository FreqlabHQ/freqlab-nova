use super::*;
use crate::offline::OfflineRunner;
use crate::{Dsp, DspContext};

/// A voice that outputs its key while held and fades over 4 samples once released.
#[derive(Default)]
struct Probe {
    key: u8,
    level: f32,
    releasing: bool,
    last: Option<NoteStart>,
    starts: u32,
    controllers: Vec<(u8, f32)>,
    wheel: Option<f32>,
    /// The bend its last render span came with, in semitones.
    bend: f32,
    pressure: Option<f32>,
    expression_changes: u32,
    release_velocity: Option<f32>,
}

impl Voice for Probe {
    fn start(&mut self, note: NoteStart) {
        *self = Probe {
            key: note.key,
            level: 1.0,
            releasing: false,
            last: Some(note),
            starts: self.starts + 1,
            controllers: std::mem::take(&mut self.controllers),
            ..Probe::default()
        };
    }
    fn controller(&mut self, controller: u8, value: f32) {
        self.controllers.push((controller, value));
    }
    fn pitch_wheel(&mut self, value: f32) {
        self.wheel = Some(value);
    }
    fn channel_pressure(&mut self, value: f32) {
        self.pressure = Some(value);
    }
    fn expression_changed(&mut self, _expression: &Expression) {
        self.expression_changes += 1;
    }
    fn release(&mut self) {
        self.releasing = true;
    }
    fn release_with(&mut self, release: NoteRelease) {
        self.release_velocity = Some(release.velocity);
        self.release();
    }
    fn stop(&mut self) {
        self.level = 0.0;
    }
    fn is_finished(&self) -> bool {
        self.level <= 0.0
    }
}

struct Synth {
    poly: Polyphony<Probe>,
}

impl Dsp for Synth {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Synth {
            poly: Polyphony::new(
                (0..2)
                    .map(|_| Probe {
                        controllers: Vec::with_capacity(16),
                        ..Probe::default()
                    })
                    .collect(),
            ),
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        self.poly.process(
            block,
            |span, block| {
                let range = span.range();
                let mut keys = [0.0_f32; 64];
                span.for_each(|voice, _, bend| {
                    voice.bend = bend;
                    for frame in range.clone() {
                        keys[frame] += voice.key as f32 * voice.level;
                        if voice.releasing {
                            voice.level = (voice.level - 0.25).max(0.0);
                        }
                    }
                });
                if let Some(out) = block.channel_mut(0) {
                    out[range.clone()].copy_from_slice(&keys[range]);
                }
            },
            |_| {},
        );
    }
}

fn on(time: u32, key: u8) -> Event {
    Event {
        time,
        kind: EventKind::NoteOn {
            key,
            channel: 0,
            velocity: 1.0,
            note_id: -1,
            port: 0,
        },
    }
}

fn off(time: u32, key: u8) -> Event {
    Event {
        time,
        kind: EventKind::NoteOff {
            key: Some(key),
            channel: Some(0),
            velocity: 0.0,
            note_id: -1,
            port: 0,
        },
    }
}

#[test]
fn notes_start_on_their_sample_release_and_end() {
    let mut runner =
        OfflineRunner::<Synth>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 1);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(4, 60), off(8, 60)]);
    // Silent before the note, the key while held, then a 4-sample fade.
    assert_eq!(&block[0][..4], &[0.0; 4]);
    assert_eq!(&block[0][4..8], &[60.0; 4]);
    assert_eq!(&block[0][8..12], &[60.0, 45.0, 30.0, 15.0]);
    assert_eq!(&block[0][12..], &[0.0; 4]);
    // The voice was freed and its end reported to the host.
    assert_eq!(runner.dsp().poly.active_count(), 0);
    assert_eq!(runner.sent_note_ends().len(), 1);
}

#[test]
fn a_third_note_steals_and_reports_the_stolen_one() {
    let mut runner =
        OfflineRunner::<Synth>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 1);
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(&mut block, &[on(0, 60), on(1, 62), on(2, 64)]);
    assert_eq!(runner.dsp().poly.active_count(), 2);
    assert_eq!(runner.sent_note_ends().len(), 1, "the stolen note ended");
    // Two voices at the end: 62 and 64 (60 was the oldest).
    assert_eq!(block[0][7], 62.0 + 64.0);
}

#[test]
fn a_reset_reports_the_notes_it_cut_off() {
    let mut runner =
        OfflineRunner::<Synth>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 1);
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(&mut block, &[on(0, 60), on(1, 62)]);
    assert_eq!(runner.sent_note_ends().len(), 0);
    // A host reset, or the output guard after a NaN.
    runner.dsp_mut().poly.reset();
    runner.process_block(&mut block, &[]);
    assert_eq!(runner.sent_note_ends().len(), 2);
    assert!(runner.sent_note_ends().iter().all(|end| end.time == 0));
    runner.process_block(&mut block, &[]);
    assert_eq!(runner.sent_note_ends().len(), 0, "reported once");
}

fn cc(time: u32, channel: u8, controller: u8, down: bool) -> Event {
    Event {
        time,
        kind: EventKind::Control {
            channel,
            controller,
            value: if down { 1.0 } else { 0.0 },
        },
    }
}

fn runner(voices: usize) -> OfflineRunner<Synth> {
    let mut runner =
        OfflineRunner::<Synth>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 1);
    runner.dsp_mut().poly = Polyphony::new((0..voices).map(|_| Probe::default()).collect());
    runner
}

/// Keys of the voices still held (not releasing).
fn held(runner: &OfflineRunner<Synth>) -> Vec<u8> {
    let poly = &runner.dsp().poly;
    poly.allocator()
        .active()
        .filter(|&slot| !poly.allocator().is_releasing(slot))
        .map(|slot| poly.voices()[slot].key)
        .collect()
}

#[test]
fn the_sustain_pedal_holds_released_keys_until_it_lifts() {
    let mut runner = runner(4);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 60), cc(1, 0, 64, true), off(2, 60)]);
    assert_eq!(held(&runner), [60], "the pedal holds it");
    // The same key again: the held one rings out, the new one plays.
    runner.process_block(&mut block, &[on(0, 60), off(1, 60)]);
    assert_eq!(held(&runner), [60]);
    assert_eq!(
        runner.dsp().poly.active_count(),
        1,
        "the old voice faded and ended"
    );
    runner.process_block(&mut block, &[cc(0, 0, 64, false)]);
    assert!(held(&runner).is_empty());
    assert_eq!(runner.dsp().poly.active_count(), 0);
    assert_eq!(runner.sent_note_ends().len(), 1);
}

#[test]
fn sostenuto_holds_only_the_notes_down_when_it_was_pressed() {
    let mut runner = runner(4);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(
        &mut block,
        &[
            on(0, 60),
            cc(1, 0, 66, true),
            on(2, 64),
            off(3, 60),
            off(4, 64),
        ],
    );
    assert_eq!(held(&runner), [60]);
    runner.process_block(&mut block, &[cc(0, 0, 66, false)]);
    assert!(held(&runner).is_empty());
}

#[test]
fn mono_plays_the_last_key_and_returns_to_the_one_still_held() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_mode(VoiceMode::Mono);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 60), on(4, 64)]);
    assert_eq!(held(&runner), [64]);
    assert_eq!(runner.dsp().poly.active_count(), 1, "one voice");
    assert_eq!(
        runner.sent_note_ends().len(),
        0,
        "60 is still held: still a live note"
    );
    let voice = &runner.dsp().poly.voices()[0];
    let start = voice.last.unwrap();
    assert_eq!((start.legato, start.previous_key), (false, Some(60)));
    assert_eq!(voice.starts, 2, "retriggered");
    runner.process_block(&mut block, &[off(0, 64)]);
    assert_eq!(held(&runner), [60], "back to the key still down");
    runner.process_block(&mut block, &[off(0, 60)]);
    assert!(held(&runner).is_empty());
}

#[test]
fn legato_carries_the_voice_into_the_next_note() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_mode(VoiceMode::Legato);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 60), on(4, 67)]);
    let start = runner.dsp().poly.voices()[0].last.unwrap();
    assert!(start.legato);
    assert_eq!((start.key, start.previous_key), (67, Some(60)));
    // A fresh note after letting go isn't legato.
    runner.process_block(&mut block, &[off(0, 67), off(0, 60)]);
    runner.process_block(&mut block, &[]);
    runner.process_block(&mut block, &[on(0, 62)]);
    let poly = &runner.dsp().poly;
    let slot = poly.allocator().active().next().unwrap();
    assert!(!poly.voices()[slot].last.unwrap().legato);
}

#[test]
fn unison_starts_spread_voices_and_ends_the_note_once() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_unison(3);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 60)]);
    let poly = &runner.dsp().poly;
    let mut spreads: Vec<f32> = poly
        .allocator()
        .active()
        .map(|slot| poly.voices()[slot].last.unwrap().unison_spread())
        .collect();
    spreads.sort_by(f32::total_cmp);
    assert_eq!(spreads, [-1.0, 0.0, 1.0]);
    runner.process_block(&mut block, &[off(0, 60)]);
    assert_eq!(runner.dsp().poly.active_count(), 0);
    assert_eq!(runner.sent_note_ends().len(), 1, "one note, one end");
}

#[test]
fn an_mpe_master_pedal_holds_its_whole_zone() {
    let mut runner = runner(4);
    let poly = Polyphony::new((0..4).map(|_| Probe::default()).collect()).with_mpe(Mpe::default());
    runner.dsp_mut().poly = poly;
    let member = |event: Event| Event {
        kind: match event.kind {
            EventKind::NoteOn { key, .. } => EventKind::NoteOn {
                key,
                channel: 3,
                velocity: 1.0,
                note_id: -1,
                port: 0,
            },
            EventKind::NoteOff { key, .. } => EventKind::NoteOff {
                key,
                channel: Some(3),
                velocity: 0.0,
                note_id: -1,
                port: 0,
            },
            other => other,
        },
        ..event
    };
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(
        &mut block,
        &[member(on(0, 60)), cc(1, 0, 64, true), member(off(2, 60))],
    );
    assert_eq!(held(&runner), [60]);
    runner.process_block(&mut block, &[cc(0, 0, 64, false)]);
    assert!(held(&runner).is_empty());
}

#[test]
fn mono_ends_each_note_once_when_its_key_goes_up() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_mode(VoiceMode::Mono);
    let mut block = vec![vec![0.0; 16]];
    // A on, B on: A's key is still down, so A is still a live note.
    runner.process_block(&mut block, &[on(0, 60), on(1, 64)]);
    assert_eq!(runner.sent_note_ends().len(), 0);
    // B off: back to A, B is over.
    runner.process_block(&mut block, &[off(0, 64)]);
    assert_eq!(runner.sent_note_ends().len(), 1);
    // A off: it releases and ends once (the fade takes 4 samples).
    runner.process_block(&mut block, &[off(0, 60)]);
    assert_eq!(runner.sent_note_ends().len(), 1);
    runner.process_block(&mut block, &[]);
    assert_eq!(runner.sent_note_ends().len(), 0, "no second end for A");
    // An older key lifted while another sounds ends at once.
    runner.process_block(&mut block, &[on(0, 60), on(1, 64), off(2, 60)]);
    assert_eq!(runner.sent_note_ends().len(), 1);
    assert_eq!(held(&runner), [64]);
}

#[test]
fn legato_needs_a_key_down_not_just_the_pedal() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_mode(VoiceMode::Legato);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(
        &mut block,
        &[cc(0, 0, 64, true), on(1, 60), off(2, 60), on(3, 62)],
    );
    let poly = &runner.dsp().poly;
    let slot = poly.allocator().active().next().unwrap();
    assert!(
        !poly.voices()[slot].last.unwrap().legato,
        "the pedal held 60, no key was down"
    );
}

#[test]
fn unison_voices_keep_their_side_through_legato() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_mode(VoiceMode::Legato);
    runner.dsp_mut().poly.set_unison(3);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 60)]);
    let spread = |runner: &OfflineRunner<Synth>| {
        let poly = &runner.dsp().poly;
        poly.allocator()
            .active()
            .map(|slot| (slot, poly.voices()[slot].last.unwrap().unison_spread()))
            .collect::<Vec<_>>()
    };
    let before = spread(&runner);
    runner.process_block(&mut block, &[on(0, 67)]);
    assert_eq!(spread(&runner), before);
}

#[test]
fn the_soft_pedal_marks_new_notes() {
    let mut runner = runner(4);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(
        &mut block,
        &[
            on(0, 60),
            cc(1, 0, 67, true),
            on(2, 64),
            cc(3, 0, 67, false),
            on(4, 67),
        ],
    );
    let poly = &runner.dsp().poly;
    let soft: Vec<(u8, bool)> = poly
        .allocator()
        .active()
        .map(|slot| {
            (
                poly.voices()[slot].key,
                poly.voices()[slot].last.unwrap().soft,
            )
        })
        .collect();
    assert!(
        soft.contains(&(60, false)) && soft.contains(&(64, true)) && soft.contains(&(67, false)),
        "{soft:?}"
    );
}

#[test]
fn a_steal_policy_keeps_the_outer_keys_and_unison_siblings() {
    let mut runner = runner(4);
    runner
        .dsp_mut()
        .poly
        .set_steal_policy(crate::StealPolicy::ProtectOuter);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 40), on(1, 72), on(2, 60), on(3, 64)]);
    runner.process_block(&mut block, &[on(0, 67)]);
    let mut keys = held(&runner);
    keys.sort();
    assert_eq!(
        keys,
        [40, 64, 67, 72],
        "an inner key went, not the bass or the top"
    );

    // Two unison voices for a new lowest note: they take two others, not each other.
    runner
        .dsp_mut()
        .poly
        .set_steal_policy(crate::StealPolicy::Lowest);
    runner.dsp_mut().poly.set_unison(2);
    runner.process_block(&mut block, &[on(0, 30)]);
    let mut keys = held(&runner);
    keys.sort();
    assert_eq!(keys, [30, 30, 67, 72]);
}

fn two_voices() -> OfflineRunner<Synth> {
    OfflineRunner::<Synth>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 1)
}

#[test]
fn with_stealing_off_a_note_without_a_free_voice_isnt_played() {
    let mut runner = two_voices();
    runner.dsp_mut().poly.set_stealing(false);
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(&mut block, &[on(0, 60), on(1, 62), on(2, 64)]);
    assert_eq!(block[0][7], 60.0 + 62.0, "the first two keep playing");
    assert_eq!(
        runner.sent_note_ends().len(),
        1,
        "the host hears the third ended"
    );
    // A releasing voice isn't free either; once it has finished, a note plays.
    runner.process_block(&mut block, &[off(0, 60), on(1, 65)]);
    assert_eq!(block[0][1], 45.0 + 62.0, "65 refused while 60 releases");
    runner.process_block(&mut block, &[on(0, 67)]);
    assert_eq!(block[0][7], 62.0 + 67.0);
}

#[test]
fn a_note_filter_plays_its_keys_and_channels_and_passes_on_the_rest() {
    let mut runner = two_voices();
    runner.dsp_mut().poly.set_note_filter(NoteFilter {
        low_key: 0,
        high_key: 61,
        channels: 0b1,
    });
    let mut block = vec![vec![0.0; 8]];
    let on_channel = |key, channel| Event {
        time: 0,
        kind: EventKind::NoteOn {
            key,
            channel,
            velocity: 1.0,
            note_id: -1,
            port: 0,
        },
    };
    runner.process_block(&mut block, &[on(0, 60), on(0, 64), on_channel(48, 1)]);
    assert_eq!(
        block[0][7], 60.0,
        "64 is above the range, channel 2 isn't played"
    );
    assert_eq!(runner.dsp().poly.active_count(), 1);
    assert!(NoteFilter::keys(36, 48).accepts(40, 9));
    assert!(!NoteFilter::keys(36, 48).accepts(49, 0));
    assert_eq!(NoteFilter::default(), NoteFilter::ALL);
}

#[test]
fn voices_hear_controllers_the_wheel_and_pressure_on_their_channel() {
    let mut runner = two_voices();
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(
        &mut block,
        &[
            on(0, 60),
            Event::cc(1, 1, 0.5),
            Event {
                time: 1,
                kind: EventKind::Control {
                    channel: 4,
                    controller: 2,
                    value: 1.0,
                },
            },
            Event {
                time: 2,
                kind: EventKind::PitchBend {
                    channel: 0,
                    value: -0.5,
                },
            },
            Event {
                time: 3,
                kind: EventKind::Pressure {
                    channel: 0,
                    key: None,
                    value: 0.25,
                },
            },
        ],
    );
    let voice = runner
        .dsp()
        .poly
        .voices()
        .iter()
        .find(|voice| voice.key == 60)
        .unwrap();
    assert_eq!(voice.controllers, [(1, 0.5)], "not channel 5's controller");
    assert_eq!(voice.wheel, Some(-0.5));
    assert_eq!(voice.pressure, Some(0.25));
}

#[test]
fn reset_all_controllers_lifts_the_pedals_and_centres_the_wheel() {
    let mut runner = two_voices();
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(
        &mut block,
        &[
            on(0, 60),
            Event::cc(0, 64, 1.0),
            Event {
                time: 0,
                kind: EventKind::PitchBend {
                    channel: 0,
                    value: 1.0,
                },
            },
            off(1, 60),
        ],
    );
    assert!(runner.dsp().poly.is_sustain_down(0));
    assert_eq!(block[0][7], 60.0, "held by the pedal");
    runner.process_block(&mut block, &[Event::cc(0, 121, 0.0)]);
    assert!(!runner.dsp().poly.is_sustain_down(0));
    assert_eq!(&block[0][..5], &[60.0, 45.0, 30.0, 15.0, 0.0], "released");
    assert_eq!(runner.sent_note_ends().len(), 1);
}

#[test]
fn a_minimum_subdivision_moves_close_events_to_the_last_split() {
    for (strict, first_sounding) in [(false, 4), (true, 0)] {
        let mut runner = two_voices();
        runner.dsp_mut().poly.set_min_subdivision(8, strict);
        let mut block = vec![vec![0.0; 16]];
        runner.process_block(&mut block, &[on(4, 60), on(6, 62)]);
        let first = block[0].iter().position(|&value| value > 0.0).unwrap();
        assert_eq!(first, first_sounding, "strict {strict}");
        // 62 came 2 samples after the split and starts with it.
        assert_eq!(block[0][first], 60.0 + 62.0, "strict {strict}");
    }
}

#[test]
fn voices_hear_their_expression_change() {
    let mut runner = two_voices();
    runner.dsp_mut().poly = Polyphony::new(vec![Probe::default(), Probe::default()])
        .with_mpe(crate::expression::Mpe::default());
    let mut block = vec![vec![0.0; 8]];
    let note = Event {
        time: 0,
        kind: EventKind::NoteOn {
            key: 60,
            channel: 1,
            velocity: 1.0,
            note_id: -1,
            port: 0,
        },
    };
    runner.process_block(
        &mut block,
        &[
            note,
            Event {
                time: 1,
                kind: EventKind::PitchBend {
                    channel: 1,
                    value: 0.5,
                },
            },
            Event {
                time: 2,
                kind: EventKind::PitchBend {
                    channel: 2,
                    value: 0.5,
                },
            },
        ],
    );
    let voice = runner
        .dsp()
        .poly
        .voices()
        .iter()
        .find(|v| v.key == 60)
        .unwrap();
    assert_eq!(voice.expression_changes, 1, "its own channel's bend only");
    assert_eq!(voice.wheel, None, "MPE bends come as expression");
}

#[test]
fn a_pitch_bend_moves_the_voices_on_its_own_channel_only() {
    let on_channel = |key, channel| Event {
        time: 0,
        kind: EventKind::NoteOn {
            key,
            channel,
            velocity: 1.0,
            note_id: -1,
            port: 0,
        },
    };
    let bend = |time, channel, value| Event {
        time,
        kind: EventKind::PitchBend { channel, value },
    };
    let bend_of = |runner: &OfflineRunner<Synth>, key| {
        let voices = runner.dsp().poly.voices();
        voices.iter().find(|voice| voice.key == key).unwrap().bend
    };
    let mut runner = two_voices();
    runner.dsp_mut().poly =
        Polyphony::new(vec![Probe::default(), Probe::default()]).with_bend_range(12.0);
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(
        &mut block,
        &[
            on_channel(60, 0),
            on_channel(72, 1),
            bend(1, 1, 0.5),
            // A channel with no voice.
            bend(2, 5, -1.0),
        ],
    );
    assert_eq!(bend_of(&runner, 60), 0.0);
    assert_eq!(bend_of(&runner, 72), 6.0);

    // Reset All Controllers centres its own channel's wheel.
    runner.process_block(&mut block, &[bend(0, 0, -0.25), cc(1, 1, 121, false)]);
    assert_eq!(bend_of(&runner, 60), -3.0);
    assert_eq!(bend_of(&runner, 72), 0.0);
}

fn off_with(time: u32, key: u8, channel: u8, velocity: f32) -> Event {
    Event {
        time,
        kind: EventKind::NoteOff {
            key: Some(key),
            channel: Some(channel),
            velocity,
            note_id: -1,
            port: 0,
        },
    }
}

fn voice_on(runner: &OfflineRunner<Synth>, key: u8, channel: u8) -> &Probe {
    let poly = &runner.dsp().poly;
    let slot = (0..poly.voices().len())
        .find(|&slot| {
            poly.allocator()
                .voice(slot)
                .is_some_and(|id| id.key == key && id.channel == channel)
        })
        .expect("a voice plays the note");
    &poly.voices()[slot]
}

#[test]
fn voices_get_their_note_offs_release_velocity_also_through_the_pedal() {
    let mut plain = runner(2);
    let mut block = vec![vec![0.0; 8]];
    plain.process_block(&mut block, &[on(0, 60), off_with(2, 60, 0, 0.75)]);
    assert_eq!(plain.dsp().poly.voices()[0].release_velocity, Some(0.75));

    let mut runner = runner_with_pedal_released_later();
    let voice = runner
        .dsp()
        .poly
        .voices()
        .iter()
        .find(|voice| voice.key == 62)
        .unwrap();
    assert_eq!(
        voice.release_velocity,
        Some(0.375),
        "the key's velocity when the pedal let it go"
    );
    // A key still down when All Notes Off releases it: no note-off, velocity 0.
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(
        &mut block,
        &[
            on(0, 64),
            Event {
                time: 2,
                kind: EventKind::AllNotesOff { channel: None },
            },
        ],
    );
    let voice = runner
        .dsp()
        .poly
        .voices()
        .iter()
        .find(|voice| voice.key == 64)
        .unwrap();
    assert_eq!(voice.release_velocity, Some(0.0));
}

fn runner_with_pedal_released_later() -> OfflineRunner<Synth> {
    let mut runner = runner(2);
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(
        &mut block,
        &[cc(0, 0, 64, true), on(0, 62), off_with(2, 62, 0, 0.375)],
    );
    assert_eq!(
        runner.dsp().poly.voices()[0].release_velocity,
        None,
        "the pedal holds it"
    );
    runner.process_block(&mut block, &[cc(1, 0, 64, false)]);
    runner
}

/// FL Studio's "Send MOD X as polyphonic aftertouch" sends the pressure with the note:
/// before or after the note-on at the same time, the voice starts with it.
#[test]
fn polyphonic_pressure_at_a_notes_start_reaches_it_whichever_comes_first() {
    let pressure = |time, key, value| Event {
        time,
        kind: EventKind::Pressure {
            channel: 0,
            key: Some(key),
            value,
        },
    };
    let mut chord = runner(2);
    let mut block = vec![vec![0.0; 8]];
    chord.process_block(
        &mut block,
        &[
            pressure(1, 60, 0.25),
            on(1, 60),
            on(1, 64),
            pressure(1, 64, 0.5),
        ],
    );
    let poly = &chord.dsp().poly;
    let pressure_of = |key: u8| {
        (0..2)
            .find(|&slot| poly.allocator().voice(slot).is_some_and(|id| id.key == key))
            .map(|slot| poly.expressions().get(slot).pressure)
    };
    assert_eq!(pressure_of(60), Some(0.25), "pressure before the note-on");
    assert_eq!(pressure_of(64), Some(0.5), "pressure after the note-on");

    // Pressure for a key that isn't sounding, at another time or in an earlier block, is
    // not a later note's.
    let mut late = runner(2);
    late.process_block(&mut block, &[pressure(0, 60, 0.75), on(1, 60)]);
    late.process_block(&mut block, &[pressure(7, 62, 0.75)]);
    late.process_block(&mut block, &[on(7, 62)]);
    let poly = &late.dsp().poly;
    for slot in 0..2 {
        assert_eq!(poly.expressions().get(slot).pressure, 0.0);
    }
}

/// FL Studio sends a note's colour as its MIDI channel: the same key in two colours is
/// two notes, each released by its own note-off, and each voice knows its channel.
#[test]
fn the_same_key_on_two_channels_is_two_notes() {
    let on_channel = |key, channel| Event {
        time: 0,
        kind: EventKind::NoteOn {
            key,
            channel,
            velocity: 1.0,
            note_id: -1,
            port: 0,
        },
    };
    let mut runner = runner(2);
    let mut block = vec![vec![0.0; 8]];
    runner.process_block(
        &mut block,
        &[
            on_channel(60, 0),
            on_channel(60, 3),
            off_with(6, 60, 3, 0.5),
        ],
    );
    assert_eq!(voice_on(&runner, 60, 3).last.unwrap().channel, 3);
    assert!(voice_on(&runner, 60, 3).releasing);
    assert!(!voice_on(&runner, 60, 0).releasing);
}

/// The allocator always has a slot, so a note started with no voices would hold one that
/// no voice ever finishes.
#[test]
fn notes_pass_by_a_polyphony_with_no_voices() {
    let mut runner = runner(0);
    let mut block = vec![vec![0.0; 8]];
    let choke = Event {
        time: 2,
        kind: EventKind::Choke {
            key: Some(60),
            channel: Some(0),
            note_id: -1,
        },
    };
    runner.process_block(&mut block, &[on(0, 60), choke, off(4, 60)]);
    assert_eq!(runner.dsp().poly.active_count(), 0);
    assert_eq!(block[0], [0.0; 8]);
    assert!(runner.sent_note_ends().is_empty());
}

/// [`Synth`] with a double-precision block.
struct DoubleSynth {
    poly: Polyphony<Probe>,
}

impl Dsp for DoubleSynth {
    type Sample = f64;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        DoubleSynth {
            poly: Polyphony::new(vec![Probe::default()]),
        }
    }
    fn process(&mut self, block: &mut Block<'_, f64>) {
        self.poly.process(
            block,
            |span, block| {
                let range = span.range();
                let Some(out) = block.channel_mut(0) else {
                    return;
                };
                span.for_each(|voice, _, _| {
                    for sample in &mut out[range.clone()] {
                        *sample += f64::from(voice.key) * f64::from(voice.level);
                        if voice.releasing {
                            voice.level = (voice.level - 0.25).max(0.0);
                        }
                    }
                });
            },
            |_| {},
        );
    }
}

#[test]
fn a_double_precision_dsp_plays_notes_through_polyphony() {
    let mut runner =
        OfflineRunner::<DoubleSynth>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 1);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(4, 60), off(8, 60)]);
    assert_eq!(&block[0][..4], &[0.0; 4]);
    assert_eq!(&block[0][4..8], &[60.0; 4]);
    assert_eq!(&block[0][8..12], &[60.0, 45.0, 30.0, 15.0]);
    assert_eq!(&block[0][12..], &[0.0; 4]);
    assert_eq!(runner.sent_note_ends().len(), 1);
}

fn ended_keys(runner: &OfflineRunner<Synth>) -> Vec<i16> {
    let mut keys: Vec<_> = runner.sent_note_ends().iter().map(|end| end.key).collect();
    keys.sort_unstable();
    keys
}

#[test]
fn a_mono_voice_that_finishes_with_its_key_down_ends_its_note_once() {
    let mut runner = runner(4);
    runner.dsp_mut().poly.set_mode(VoiceMode::Mono);
    let mut block = vec![vec![0.0; 16]];
    runner.process_block(&mut block, &[on(0, 60)]);
    // The sound runs out while the key is held (a one-shot sample, a decayed pluck).
    runner.dsp_mut().poly.voices_mut()[0].stop();
    runner.process_block(&mut block, &[]);
    assert_eq!(ended_keys(&runner), [60]);
    runner.process_block(&mut block, &[off(0, 60)]);
    assert!(ended_keys(&runner).is_empty(), "already ended");
}

#[test]
fn a_reset_or_a_mode_change_ends_the_held_keys_that_were_not_sounding() {
    for change in [(|poly| poly.reset()) as fn(&mut Polyphony<Probe>), |poly| {
        poly.set_mode(VoiceMode::Poly)
    }] {
        let mut runner = runner(4);
        runner.dsp_mut().poly.set_mode(VoiceMode::Mono);
        let mut block = vec![vec![0.0; 16]];
        // 64 sounds; 60 is held underneath it, a live note for the host with no voice.
        runner.process_block(&mut block, &[on(0, 60), on(4, 64)]);
        change(&mut runner.dsp_mut().poly);
        let mut ended = Vec::new();
        for events in [&[][..], &[], &[off(0, 60), off(0, 64)]] {
            runner.process_block(&mut block, events);
            ended.extend(ended_keys(&runner));
        }
        ended.sort_unstable();
        assert_eq!(ended, [60, 64], "each note ends once");
    }
}
