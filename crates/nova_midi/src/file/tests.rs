use super::*;

fn event(tick: u64, event: TrackEvent) -> TimedEvent {
    TimedEvent { tick, event }
}

#[test]
fn writes_and_reads_back() {
    let file = MidiFile {
        format: 1,
        division: Division::Ppq(96),
        tracks: vec![
            vec![
                event(0, TrackEvent::Name("Tempo".into())),
                event(0, TrackEvent::Tempo(500_000)),
                event(
                    0,
                    TrackEvent::TimeSignature {
                        numerator: 6,
                        denominator_power: 3,
                        clocks_per_click: 36,
                        thirty_seconds_per_quarter: 8,
                    },
                ),
                event(192, TrackEvent::Tempo(250_000)),
            ],
            vec![
                event(0, TrackEvent::Midi([0x90, 60, 100])),
                event(96, TrackEvent::Midi([0x80, 60, 0])),
                event(100, TrackEvent::Midi([0xc1, 5, 0])),
                event(200, TrackEvent::SysEx(vec![0xf0, 0x7e, 0x01, 0xf7])),
                event(20_000, TrackEvent::Midi([0xe0, 0, 64])),
            ],
        ],
    };
    let bytes = file.to_bytes();
    assert_eq!(MidiFile::parse(&bytes).unwrap(), file);
}

#[test]
fn running_status_and_the_tempo_map() {
    // Format 0, 480 ticks: note on 60, running-status note on 64 (velocity 0 = off)
    // a quarter later, at 120 BPM then 60 BPM from tick 480.
    let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0".to_vec();
    let body = [
        0x00, 0x90, 60, 100, // note on
        0x83, 0x60, 0xff, 0x51, 0x03, 0x0f, 0x42, 0x40, // tick 480: 1 000 000 µs
        0x00, 60, 0, // running status: 60 off
        0x83, 0x60, 0xff, 0x2f, 0x00,
    ];
    bytes.extend_from_slice(b"MTrk");
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    let file = MidiFile::parse(&bytes).unwrap();
    assert_eq!(
        file.tracks[0][2],
        event(480, TrackEvent::Midi([0x90, 60, 0]))
    );
    assert!((file.seconds_at(480) - 0.5).abs() < 1e-12);
    assert!((file.seconds_at(960) - 1.5).abs() < 1e-12);
    let messages = file.messages();
    assert_eq!(messages.len(), 2);
    assert!((messages[1].0 - 0.5).abs() < 1e-12);
}

#[test]
fn many_tempo_changes_stay_fast_and_exact() {
    // 50 000 notes and 50 000 tempo changes: quadratic would take minutes.
    let mut track = Vec::new();
    for i in 0..50_000u64 {
        track.push(event(
            i * 10,
            TrackEvent::Tempo(if i % 2 == 0 { 500_000 } else { 250_000 }),
        ));
        track.push(event(i * 10 + 5, TrackEvent::Midi([0x90, 60, 100])));
    }
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(10),
        tracks: vec![track],
    };
    let started = std::time::Instant::now();
    let messages = file.messages();
    assert!(
        started.elapsed().as_secs_f64() < 2.0,
        "{:?}",
        started.elapsed()
    );
    // Tick 5 at 0.5 s per quarter of 10 ticks: 0.25 s; tick 15 is 0.5 + 5 × 0.025.
    assert!((messages[0].0 - 0.25).abs() < 1e-12);
    assert!((messages[1].0 - (0.5 + 0.125)).abs() < 1e-12);
    assert!((file.seconds_at(20) - 0.75).abs() < 1e-12);
}

/// A format 0 file in SMPTE time (`division` as its two header bytes) holding a tempo
/// event, which SMPTE time ignores, and a note on at `tick` (below 128).
fn smpte_file(division: [u8; 2], tick: u8) -> Vec<u8> {
    let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01".to_vec();
    bytes.extend_from_slice(&division);
    let body = [
        0x00, 0xff, 0x51, 0x03, 0x0f, 0x42, 0x40, // 1 000 000 µs a quarter
        tick, 0x90, 60, 100, 0x00, 0xff, 0x2f, 0x00,
    ];
    bytes.extend_from_slice(b"MTrk");
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

#[test]
fn smpte_timing_keeps_exact_seconds() {
    // E7 03: 25 frames a second, 3 ticks a frame (75 ticks a second). A note at tick 75
    // is one second in, and a tempo event doesn't move it.
    let file = MidiFile::parse(&smpte_file([0xe7, 0x03], 75)).unwrap();
    assert_eq!(
        file.division,
        Division::Smpte {
            frames_per_second: 25,
            ticks_per_frame: 3
        }
    );
    assert_eq!(file.division.ticks_per_quarter(), None);
    assert!(file.tempo_map().is_empty());
    assert_eq!(file.tracks[0][0].event, TrackEvent::Tempo(1_000_000));
    assert_eq!(file.tracks[0][1].tick, 75);
    assert_eq!(file.messages()[0].0, 1.0);
    assert_eq!(file.seconds_at(150), 2.0);
    // 24 frames of 40 ticks: 960 ticks a second.
    let file = MidiFile::parse(&smpte_file([0xe8, 0x28], 96)).unwrap();
    assert_eq!(file.messages()[0].0, 0.1);
}

#[test]
fn an_smpte_file_reads_back_as_it_was_written() {
    // Written back with a quarter-note division, the tempo event would come alive and
    // move the note from 1.0 s to 2.0 s.
    for division in [[0xe7, 0x03], [0xe8, 0x28], [0xe3, 0x50], [0xe2, 0x04]] {
        let bytes = smpte_file(division, 75);
        let file = MidiFile::parse(&bytes).unwrap();
        let written = file.to_bytes();
        assert_eq!(written, bytes, "{division:x?}");
        let reread = MidiFile::parse(&written).unwrap();
        assert_eq!(reread, file);
        assert_eq!(reread.messages(), file.messages());
    }
}

#[test]
fn a_time_signature_keeps_its_metronome_and_beat_bytes() {
    // 7/8, a click every 36 MIDI clocks, 8 thirty-seconds to the quarter.
    let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0".to_vec();
    let body = [
        0x00, 0xff, 0x58, 0x04, 7, 3, 36, 8, // time signature
        0x00, 0xff, 0x58, 0x02, 3, 2, // not the four bytes a time signature has
        0x00, 0xff, 0x2f, 0x00,
    ];
    bytes.extend_from_slice(b"MTrk");
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    let file = MidiFile::parse(&bytes).unwrap();
    assert_eq!(
        file.tracks[0][0].event,
        TrackEvent::TimeSignature {
            numerator: 7,
            denominator_power: 3,
            clocks_per_click: 36,
            thirty_seconds_per_quarter: 8,
        }
    );
    assert_eq!(file.tracks[0][1].event, TrackEvent::Meta(0x58, vec![3, 2]));
    assert_eq!(file.to_bytes(), bytes);
}

#[test]
fn a_midi_event_that_is_not_a_channel_message_is_left_out_of_the_file() {
    // Written as they stand, a clock byte or a data byte in a status's place would
    // make a file the parser refuses.
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(96),
        tracks: vec![vec![
            event(0, TrackEvent::Midi([0x90, 60, 100])),
            event(10, TrackEvent::Midi([0xf8, 0, 0])),
            event(20, TrackEvent::Midi([0x40, 1, 2])),
            event(30, TrackEvent::Midi([0x80, 60, 0])),
        ]],
    };
    let reread = MidiFile::parse(&file.to_bytes()).unwrap();
    assert_eq!(
        reread.tracks[0],
        [
            event(0, TrackEvent::Midi([0x90, 60, 100])),
            event(30, TrackEvent::Midi([0x80, 60, 0])),
        ]
    );
}

#[test]
fn sysex_escapes_round_trip() {
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(96),
        tracks: vec![vec![
            event(0, TrackEvent::SysEx(vec![0xf0, 0x43, 0x12])),
            event(10, TrackEvent::SysExEscape(vec![0x00, 0x01, 0xf7])),
            event(20, TrackEvent::SysExEscape(vec![0xf8])),
        ]],
    };
    assert_eq!(MidiFile::parse(&file.to_bytes()).unwrap(), file);
}

#[test]
fn stray_system_bytes_are_refused() {
    let bytes = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x04\x00\xf8\x00\x00";
    assert_eq!(
        MidiFile::parse(bytes),
        Err(ParseError::SystemStatus {
            status: 0xf8,
            at: 23
        })
    );
}

#[test]
fn damaged_files_are_errors_not_panics() {
    assert!(MidiFile::parse(b"").is_err());
    assert!(MidiFile::parse(b"MThd\0\0\0\x06\0\0\0\x01\x01").is_err());
    let mut truncated = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x10\x00\x90".to_vec();
    assert!(MidiFile::parse(&truncated).is_err());
    truncated.extend_from_slice(&[0xff; 32]);
    let _ = MidiFile::parse(&truncated);
    // A data byte with no status.
    let bytes = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x03\x00\x40\x40";
    assert_eq!(
        MidiFile::parse(bytes),
        Err(ParseError::DataWithoutStatus { at: 23 })
    );
    assert_eq!(MidiFile::parse(b"RIFF"), Err(ParseError::NotMidi));
    assert_eq!(
        MidiFile::parse(b"MThd\0\0\0\x06\0\x03\0\x01\x01\xe0"),
        Err(ParseError::UnknownFormat(3))
    );
    assert_eq!(
        ParseError::Truncated { at: 14 }.to_string(),
        "truncated at byte 14"
    );
}

#[test]
fn damaged_files_that_still_parse_survive_a_rewrite() {
    // Every kind of event, then bytes flipped at random (xorshift, a fixed seed): the
    // parser must not panic, and whatever it accepts must come back from the writer
    // with the same division, ticks and events.
    let file = MidiFile {
        format: 1,
        division: Division::Ppq(96),
        tracks: vec![
            vec![
                event(0, TrackEvent::Name("Tempo".into())),
                event(0, TrackEvent::Tempo(500_000)),
                event(
                    4,
                    TrackEvent::TimeSignature {
                        numerator: 6,
                        denominator_power: 3,
                        clocks_per_click: 24,
                        thirty_seconds_per_quarter: 8,
                    },
                ),
                event(
                    9,
                    TrackEvent::KeySignature {
                        sharps: 2,
                        minor: false,
                    },
                ),
            ],
            vec![
                event(0, TrackEvent::Midi([0x90, 60, 100])),
                event(96, TrackEvent::Midi([0x80, 60, 0])),
                event(100, TrackEvent::Midi([0xc1, 5, 0])),
                event(200, TrackEvent::SysEx(vec![0xf0, 0x7e, 0x01, 0xf7])),
                event(300, TrackEvent::SysExEscape(vec![0xf8])),
                event(20_000, TrackEvent::Meta(0x7f, vec![0, 0x21, 0x09])),
            ],
        ],
    };
    let valid = file.to_bytes();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut accepted = 0;
    for _ in 0..20_000 {
        let mut bytes = valid.clone();
        for _ in 0..=random() % 3 {
            let at = random() as usize % bytes.len();
            bytes[at] = random() as u8;
        }
        let Ok(parsed) = MidiFile::parse(&bytes) else {
            continue;
        };
        accepted += 1;
        let reread = MidiFile::parse(&parsed.to_bytes()).unwrap();
        assert_eq!(reread.division, parsed.division, "{bytes:x?}");
        assert_eq!(reread.tracks, parsed.tracks, "{bytes:x?}");
    }
    assert!(accepted > 1_000, "{accepted} mutations parsed");
}

#[test]
fn typed_meta_events_round_trip() {
    let events = vec![
        event(
            0,
            TrackEvent::Text {
                kind: text::COPYRIGHT,
                text: "(c) Nova".into(),
            },
        ),
        event(
            0,
            TrackEvent::Text {
                kind: text::LYRIC,
                text: "la".into(),
            },
        ),
        event(
            0,
            TrackEvent::Text {
                kind: text::MARKER,
                text: "Verse".into(),
            },
        ),
        event(
            0,
            TrackEvent::KeySignature {
                sharps: -3,
                minor: true,
            },
        ),
        event(
            0,
            TrackEvent::SmpteOffset {
                rate: 1,
                hours: 1,
                minutes: 2,
                seconds: 3,
                frames: 4,
                subframes: 50,
            },
        ),
        event(10, TrackEvent::Meta(0x7f, vec![0, 0x21, 0x09])),
    ];
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(96),
        tracks: vec![events.clone()],
    };
    let bytes = file.to_bytes();
    // Key signature: FF 59 02 FD 01 (three flats, minor); SMPTE offset rate bits.
    assert!(
        bytes
            .windows(5)
            .any(|w| w == [0xff, 0x59, 0x02, 0xfd, 0x01])
    );
    assert!(
        bytes
            .windows(8)
            .any(|w| w == [0xff, 0x54, 0x05, 0x21, 2, 3, 4, 50])
    );
    assert_eq!(MidiFile::parse(&bytes).unwrap().tracks[0], events);
}

#[test]
fn format_2_tracks_keep_their_own_tempo() {
    // Two independent sequences: the first at 60 BPM, the second at 120 BPM (default).
    let file = MidiFile {
        format: 2,
        division: Division::Ppq(480),
        tracks: vec![
            vec![
                event(0, TrackEvent::Tempo(1_000_000)),
                event(480, TrackEvent::Midi([0x90, 60, 100])),
            ],
            vec![event(480, TrackEvent::Midi([0x91, 64, 100]))],
        ],
    };
    let parsed = MidiFile::parse(&file.to_bytes()).unwrap();
    assert_eq!(parsed.format, 2);
    assert_eq!(parsed.tracks.len(), 2);
    assert_eq!(parsed.track_seconds_at(0, 480), 1.0);
    assert_eq!(parsed.track_seconds_at(1, 480), 0.5);
    assert_eq!(
        parsed.messages(),
        vec![(0.5, [0x91, 64, 100]), (1.0, [0x90, 60, 100])]
    );
    // Format 1 shares the first track's tempo.
    let shared = MidiFile {
        format: 1,
        ..parsed
    };
    assert_eq!(shared.track_seconds_at(1, 480), 1.0);
}

#[test]
fn notes_pair_with_their_note_offs() {
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(480),
        tracks: vec![vec![
            event(0, TrackEvent::Midi([0x90, 60, 100])),
            event(10, TrackEvent::Midi([0x90, 60, 90])), // the same key again
            event(20, TrackEvent::Midi([0x81, 60, 0])),  // another channel: no match
            event(30, TrackEvent::Midi([0x80, 60, 40])),
            event(40, TrackEvent::Midi([0x90, 60, 0])),
            event(50, TrackEvent::Midi([0x92, 62, 70])),
        ]],
    };
    let notes = file.notes(0);
    assert_eq!(notes.len(), 3);
    assert_eq!(
        (notes[0].start, notes[0].end, notes[0].release_velocity),
        (0, Some(30), 40)
    );
    assert_eq!(
        (notes[1].start, notes[1].end, notes[1].velocity),
        (10, Some(40), 90)
    );
    assert_eq!(
        (notes[2].channel, notes[2].key, notes[2].end),
        (2, 62, None)
    );
    assert!(file.notes(5).is_empty());
}

#[test]
fn many_notes_held_on_one_key_pair_in_order_without_rescanning() {
    // Every note on first, then every note off: each off takes the oldest note still
    // open. Quadratic pairing takes minutes at this count.
    const NOTES: u64 = 300_000;
    let ons = (0..NOTES).map(|tick| event(tick, TrackEvent::Midi([0x90, 60, 100])));
    let offs = (0..NOTES).map(|n| event(NOTES + n, TrackEvent::Midi([0x80, 60, 0])));
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(480),
        tracks: vec![ons.chain(offs).collect()],
    };
    let started = std::time::Instant::now();
    let notes = file.notes(0);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(notes.len(), NOTES as usize);
    assert_eq!((notes[0].start, notes[0].end), (0, Some(NOTES)));
    assert_eq!(
        (notes[299_999].start, notes[299_999].end),
        (299_999, Some(599_999))
    );
}

#[test]
fn the_end_of_a_track_after_its_last_event_survives_a_rewrite() {
    // One bar of 4/4 at 480 ticks holding a note a fifth of a beat long: the end of track
    // 1824 ticks after the note off is what makes the clip a bar.
    let mut bytes = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0".to_vec();
    let body = [
        0x00, 0x90, 60, 100, // note on
        0x60, 0x80, 60, 0, // tick 96: note off
        0x8e, 0x20, 0xff, 0x2f, 0x00, // tick 1920: end of track
    ];
    bytes.extend_from_slice(b"MTrk");
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    let file = MidiFile::parse(&bytes).unwrap();
    assert_eq!(
        file.tracks[0],
        [
            event(0, TrackEvent::Midi([0x90, 60, 100])),
            event(96, TrackEvent::Midi([0x80, 60, 0])),
            event(1920, TrackEvent::EndOfTrack),
        ]
    );
    assert_eq!(sequence::end_tick(&file.tracks[0]), Some(1920));
    assert_eq!(file.to_bytes(), bytes);

    // A track of nothing but its length.
    let silence = MidiFile {
        format: 0,
        division: Division::Ppq(480),
        tracks: vec![vec![event(960, TrackEvent::EndOfTrack)]],
    };
    let written = silence.to_bytes();
    assert_eq!(written[written.len() - 5..], [0x87, 0x40, 0xff, 0x2f, 0x00]);
    assert_eq!(MidiFile::parse(&written).unwrap(), silence);
}

#[test]
fn an_end_of_track_at_or_before_the_last_event_adds_nothing() {
    // Read: the usual end of track, at the last event's tick, is no event.
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(480),
        tracks: vec![vec![event(96, TrackEvent::Midi([0x90, 60, 100]))]],
    };
    let bytes = file.to_bytes();
    assert_eq!(bytes[bytes.len() - 4..], [0x00, 0xff, 0x2f, 0x00]);
    assert_eq!(MidiFile::parse(&bytes).unwrap(), file);

    // Written: one left before a later event doesn't end the track early.
    let early = MidiFile {
        tracks: vec![vec![
            event(10, TrackEvent::EndOfTrack),
            event(96, TrackEvent::Midi([0x90, 60, 100])),
        ]],
        ..file
    };
    assert_eq!(early.to_bytes(), bytes);
}

#[test]
fn what_the_format_cannot_hold_is_cut_to_fit_not_wrapped() {
    // A gap longer than a delta can state is shortened to the longest one.
    let far = 0x1000_0000 + 5;
    let file = MidiFile {
        format: 0,
        division: Division::Ppq(480),
        tracks: vec![vec![
            event(0, TrackEvent::Midi([0x90, 60, 100])),
            event(far, TrackEvent::Midi([0x80, 60, 0])),
            event(far + 7, TrackEvent::EndOfTrack),
        ]],
    };
    let reread = MidiFile::parse(&file.to_bytes()).unwrap();
    assert_eq!(
        reread.tracks[0],
        [
            event(0, TrackEvent::Midi([0x90, 60, 100])),
            event(0x0fff_ffff, TrackEvent::Midi([0x80, 60, 0])),
            event(0x0fff_ffff + 7, TrackEvent::EndOfTrack),
        ]
    );

    // The header counts tracks in 16 bits: the 65536th is left out, not counted as none.
    let crowded = MidiFile {
        format: 1,
        division: Division::Ppq(480),
        tracks: vec![Vec::new(); 65_536],
    };
    let bytes = crowded.to_bytes();
    assert_eq!(bytes[10..12], [0xff, 0xff]);
    assert_eq!(MidiFile::parse(&bytes).unwrap().tracks.len(), 65_535);
}
