//! AIFF metadata chunks: `MARK`, `INST` (sustain and release loops, key and velocity
//! ranges, gain), `COMT`, `basc` (Apple Loops) and the text chunks.

use super::{
    Cue, Instrument, LoopInfo, LoopKind, Metadata, SampleLoop, chunks, first_by_id, keep,
    push_chunk, text, u16be, u32be,
};

/// AIFF text chunks and the `INFO` ids they read as.
const TEXT: [(&[u8; 4], &str); 4] = [
    (b"NAME", "INAM"),
    (b"AUTH", "IART"),
    (b"(c) ", "ICOP"),
    (b"ANNO", "ICMT"),
];

pub(super) fn read(bytes: &[u8]) -> Metadata {
    let mut metadata = Metadata::default();
    let mut markers: Vec<(u16, u64, Option<String>)> = Vec::new();
    let mut comments: Vec<(u16, String)> = Vec::new();
    let mut inst_loops: Vec<(u16, u16, u16)> = Vec::new();
    for (id, body) in chunks(bytes, 12, true, None) {
        match &id {
            b"MARK" if body.len() >= 2 => {
                let mut at = 2;
                for _ in 0..u16be(body, 0) {
                    if at + 7 > body.len() {
                        break;
                    }
                    let id = u16be(body, at);
                    let position = u64::from(u32be(body, at + 2));
                    let length = body[at + 6] as usize;
                    let name = body.get(at + 7..at + 7 + length).and_then(text);
                    if !keep(&mut markers, (id, position, name)) {
                        break;
                    }
                    // Pascal string, padded to an even total length.
                    at += 7 + length + usize::from((length + 1) % 2 == 1);
                }
            }
            b"INST" if body.len() >= 20 => {
                let key = body[0];
                if key <= 127 {
                    metadata.root_key = Some(key);
                }
                metadata.fine_tune_cents = f32::from(body[1] as i8);
                let instrument = Instrument {
                    low_note: body[2].min(127),
                    high_note: body[3].min(127),
                    low_velocity: body[4].min(127),
                    high_velocity: body[5].min(127),
                    gain_db: u16be(body, 6) as i16,
                };
                if instrument != Instrument::default() {
                    metadata.instrument = Some(instrument);
                }
                for at in [8, 14] {
                    let mode = u16be(body, at);
                    if mode != 0 {
                        inst_loops.push((mode, u16be(body, at + 2), u16be(body, at + 4)));
                    }
                }
            }
            b"COMT" if body.len() >= 2 => {
                let mut at = 2;
                for _ in 0..u16be(body, 0) {
                    if at + 8 > body.len() {
                        break;
                    }
                    let marker = u16be(body, at + 4);
                    let length = u16be(body, at + 6) as usize;
                    if let Some(comment) = body.get(at + 8..at + 8 + length).and_then(text)
                        && !keep(&mut comments, (marker, comment))
                    {
                        break;
                    }
                    at += 8 + length + (length & 1);
                }
            }
            b"basc" if body.len() >= 18 => {
                let root = u16be(body, 8);
                metadata.loop_info = Some(LoopInfo {
                    one_shot: u16be(body, 16) == 2,
                    root_note: (root != 0 && root <= 127).then_some(root as u8),
                    beats: u32be(body, 4),
                    numerator: u16be(body, 12),
                    denominator: u16be(body, 14),
                    ..LoopInfo::default()
                });
            }
            _ => {
                if let Some((_, key)) = TEXT.iter().find(|(chunk, _)| **chunk == id)
                    && let Some(value) = text(body)
                {
                    keep(&mut metadata.info, (key.to_string(), value));
                }
            }
        }
    }
    let positions = first_by_id(markers.iter().map(|(id, position, _)| (*id, *position)));
    let mut loop_markers = Vec::new();
    for (mode, begin, end) in inst_loops {
        if let (Some(&start), Some(&end_at)) = (positions.get(&begin), positions.get(&end))
            && end_at > start
        {
            loop_markers.extend([begin, end]);
            metadata.loops.push(SampleLoop {
                start,
                end: end_at,
                kind: if mode == 2 {
                    LoopKind::PingPong
                } else {
                    LoopKind::Forward
                },
                play_count: 0,
            });
        }
    }
    // A comment for marker 0, or for a marker the file doesn't have, is a plain comment.
    for (marker, comment) in &comments {
        if *marker == 0 || !positions.contains_key(marker) {
            keep(&mut metadata.info, ("ICMT".into(), comment.clone()));
        }
    }
    let notes = first_by_id(comments);
    metadata.cues = markers
        .into_iter()
        .filter(|(id, ..)| !loop_markers.contains(id))
        .map(|(id, position, label)| Cue {
            position,
            label,
            note: notes.get(&id).cloned(),
            length: 0,
        })
        .collect();
    metadata
}

/// The AIFF chunks for `metadata` (headers included, big-endian, padded): `MARK` (cues,
/// then the loops' ends), `INST` (root key, tuning, ranges, gain; the first loop is the
/// sustain loop, the second the release loop, further loops are left out), `COMT` (cue
/// notes), `basc` and the text chunks.
pub(crate) fn aiff_chunks(metadata: &Metadata) -> Vec<u8> {
    let mut out = Vec::new();
    // Marker IDs are 16-bit: keep the first cues (four IDs are left for the loops).
    let mut markers: Vec<(u16, u32, &str)> = metadata
        .cues
        .iter()
        .take(usize::from(u16::MAX) - 4)
        .enumerate()
        .map(|(index, cue)| {
            let position = cue.position.min(u64::from(u32::MAX)) as u32;
            (
                index as u16 + 1,
                position,
                cue.label.as_deref().unwrap_or(""),
            )
        })
        .collect();
    let mut loops = [(0u16, 0u16, 0u16); 2];
    for (slot, sample_loop) in loops.iter_mut().zip(&metadata.loops) {
        let begin = markers.len() as u16 + 1;
        let clamp = |frame: u64| frame.min(u64::from(u32::MAX)) as u32;
        markers.push((begin, clamp(sample_loop.start), "loop start"));
        markers.push((begin + 1, clamp(sample_loop.end), "loop end"));
        let mode: u16 = match sample_loop.kind {
            LoopKind::PingPong => 2,
            _ => 1,
        };
        *slot = (mode, begin, begin + 1);
    }
    if !markers.is_empty() {
        let mut mark = (markers.len() as u16).to_be_bytes().to_vec();
        for (id, position, name) in &markers {
            mark.extend_from_slice(&id.to_be_bytes());
            mark.extend_from_slice(&position.to_be_bytes());
            let name = &name.as_bytes()[..name.len().min(255)];
            mark.push(name.len() as u8);
            mark.extend_from_slice(name);
            if (name.len() + 1) % 2 == 1 {
                mark.push(0);
            }
        }
        push_chunk(&mut out, b"MARK", &mark, true);
    }
    if metadata.root_key.is_some() || !metadata.loops.is_empty() || metadata.instrument.is_some() {
        let ranges = metadata.instrument.unwrap_or_default();
        let cents = metadata.fine_tune_cents.clamp(-50.0, 50.0).round() as i8;
        let mut inst = vec![
            metadata.root_key.unwrap_or(super::DEFAULT_ROOT_KEY),
            cents as u8,
            ranges.low_note,
            ranges.high_note,
            ranges.low_velocity,
            ranges.high_velocity,
        ];
        inst.extend_from_slice(&ranges.gain_db.to_be_bytes());
        for (mode, begin, end) in loops {
            for value in [mode, begin, end] {
                inst.extend_from_slice(&value.to_be_bytes());
            }
        }
        push_chunk(&mut out, b"INST", &inst, true);
    }
    let notes: Vec<(u16, &str)> = metadata
        .cues
        .iter()
        .take(usize::from(u16::MAX) - 4)
        .enumerate()
        .filter_map(|(index, cue)| cue.note.as_deref().map(|note| (index as u16 + 1, note)))
        .collect();
    if !notes.is_empty() {
        let mut comt = (notes.len() as u16).to_be_bytes().to_vec();
        for (marker, note) in notes {
            let note = &note.as_bytes()[..note.len().min(usize::from(u16::MAX))];
            comt.extend_from_slice(&0u32.to_be_bytes()); // time stamp
            comt.extend_from_slice(&marker.to_be_bytes());
            comt.extend_from_slice(&(note.len() as u16).to_be_bytes());
            comt.extend_from_slice(note);
            if note.len() % 2 == 1 {
                comt.push(0);
            }
        }
        push_chunk(&mut out, b"COMT", &comt, true);
    }
    if let Some(info) = &metadata.loop_info {
        let mut basc = Vec::with_capacity(84);
        basc.extend_from_slice(&1u32.to_be_bytes());
        basc.extend_from_slice(&info.beats.to_be_bytes());
        basc.extend_from_slice(&u16::from(info.root_note.unwrap_or(0)).to_be_bytes());
        basc.extend_from_slice(&0u16.to_be_bytes()); // scale type: unknown
        basc.extend_from_slice(&info.numerator.to_be_bytes());
        basc.extend_from_slice(&info.denominator.to_be_bytes());
        basc.extend_from_slice(&(if info.one_shot { 2u16 } else { 1 }).to_be_bytes());
        basc.resize(84, 0);
        push_chunk(&mut out, b"basc", &basc, true);
    }
    for (chunk, key) in TEXT {
        if let Some(value) = metadata.info(key) {
            push_chunk(&mut out, chunk, value.as_bytes(), true);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::parse;
    use super::*;

    #[test]
    fn aiff_markers_and_the_sustain_loop() {
        // FORM AIFF with MARK (two markers) and INST (root 48, -10 cents, loop 1 → 2).
        let mut mark = vec![0, 2];
        mark.extend_from_slice(&[0, 1, 0, 0, 0x03, 0xe8, 5]);
        mark.extend_from_slice(b"start");
        mark.extend_from_slice(&[0, 2, 0, 0, 0x07, 0xd0, 3]);
        mark.extend_from_slice(b"end");
        let mut inst = vec![48, (-10i8) as u8, 0, 127, 1, 127, 0, 0];
        inst.extend_from_slice(&[0, 1, 0, 1, 0, 2]);
        inst.extend_from_slice(&[0; 6]);
        let mut body = b"AIFF".to_vec();
        push_chunk(&mut body, b"MARK", &mark, true);
        push_chunk(&mut body, b"INST", &inst, true);
        let mut file = b"FORM".to_vec();
        file.extend_from_slice(&(body.len() as u32).to_be_bytes());
        file.extend_from_slice(&body);
        let metadata = parse(&file);
        assert_eq!(metadata.root_key, Some(48));
        assert_eq!(metadata.fine_tune_cents, -10.0);
        assert_eq!(metadata.instrument, None);
        assert_eq!(
            metadata.loops,
            [SampleLoop {
                start: 1000,
                end: 2000,
                kind: LoopKind::Forward,
                play_count: 0
            }]
        );
        // The loop's markers aren't cues.
        assert!(metadata.cues.is_empty());
    }
}
