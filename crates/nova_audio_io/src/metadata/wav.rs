//! WAV (RIFF, RF64, BW64) metadata chunks: reading them, and building them for the writers.

use super::{
    BroadcastWav, Cue, Instrument, LoopInfo, LoopKind, MAX_MARKERS, Metadata, SampleLoop, chunks,
    first_by_id, keep, push_chunk, text, u16le, u32le, u64le, walk,
};

/// `bext`'s fixed part; the coding history follows it.
const BEXT_LEN: usize = 602;
/// "Not set" for a `bext` v2 loudness field.
const NO_LOUDNESS: i16 = 0x7fff;
/// ACID flags.
const ACID_ONE_SHOT: u32 = 0x01;
const ACID_ROOT_SET: u32 = 0x02;
const ACID_STRETCH: u32 = 0x04;
const ACID_DISK_BASED: u32 = 0x08;
/// `smpl`'s pitch fraction steps in a semitone.
const PITCH_FRACTION_STEPS: f64 = (1u64 << 32) as f64;

pub(super) fn read(bytes: &[u8]) -> Metadata {
    let mut metadata = Metadata::default();
    // RF64/BW64: the 64-bit `data` size is in `ds64`, the first chunk.
    let data64 = (bytes.get(..4) != Some(b"RIFF"))
        .then(|| walk(bytes, 12, false, None).next())
        .flatten()
        .filter(|chunk| &chunk.id == b"ds64" && chunk.body.len() >= 16)
        .map(|chunk| u64le(&bytes[chunk.body], 8));
    let mut labels: Vec<(u32, String)> = Vec::new();
    let mut notes: Vec<(u32, String)> = Vec::new();
    let mut lengths: Vec<(u32, u64)> = Vec::new();
    let mut cues: Vec<(u32, u64)> = Vec::new();
    let mut smpl_tune: Option<f32> = None;
    let mut inst: Option<(u8, i8)> = None;
    for (id, body) in chunks(bytes, 12, false, data64) {
        match &id {
            b"fmt " if body.len() >= 24 && u16le(body, 0) == 0xfffe => {
                metadata.channel_mask = Some(u32le(body, 20));
            }
            b"smpl" if body.len() >= 36 => {
                let unity = u32le(body, 12);
                if unity <= 127 {
                    metadata.root_key = Some(unity as u8);
                }
                let fraction = u32le(body, 16);
                smpl_tune = Some((f64::from(fraction) / PITCH_FRACTION_STEPS * 100.0) as f32);
                for index in 0..u32le(body, 28) as usize {
                    let at = 36 + index * 24;
                    if at + 24 > body.len() {
                        break;
                    }
                    let kind = match u32le(body, at + 4) {
                        1 => LoopKind::PingPong,
                        2 => LoopKind::Backward,
                        _ => LoopKind::Forward,
                    };
                    let (start, end) = (
                        u64::from(u32le(body, at + 8)),
                        u64::from(u32le(body, at + 12)),
                    );
                    let sample_loop = SampleLoop {
                        start,
                        // smpl's end is the last frame played.
                        end: end.max(start) + 1,
                        kind,
                        play_count: u32le(body, at + 20),
                    };
                    if !keep(&mut metadata.loops, sample_loop) {
                        break;
                    }
                }
            }
            b"inst" if body.len() >= 7 => {
                inst = Some((body[0], body[1] as i8));
                metadata.instrument = Some(Instrument {
                    gain_db: i16::from(body[2] as i8),
                    low_note: body[3].min(127),
                    high_note: body[4].min(127),
                    low_velocity: body[5].min(127),
                    high_velocity: body[6].min(127),
                });
            }
            b"cue " if body.len() >= 4 => {
                for index in 0..u32le(body, 0) as usize {
                    let at = 4 + index * 24;
                    if at + 24 > body.len() {
                        break;
                    }
                    let cue = (u32le(body, at), u64::from(u32le(body, at + 20)));
                    if !keep(&mut cues, cue) {
                        break;
                    }
                }
            }
            b"LIST" if body.get(..4) == Some(b"adtl") => {
                for (sub, data) in chunks(body, 4, false, None) {
                    if data.len() < 4 || labels.len() + notes.len() + lengths.len() >= MAX_MARKERS {
                        continue;
                    }
                    let id = u32le(data, 0);
                    match &sub {
                        b"labl" => labels.extend(text(&data[4..]).map(|t| (id, t))),
                        b"note" => notes.extend(text(&data[4..]).map(|t| (id, t))),
                        b"ltxt" if data.len() >= 8 => {
                            lengths.push((id, u64::from(u32le(data, 4))));
                        }
                        _ => {}
                    }
                }
            }
            b"LIST" if matches!(body.get(..4), Some(b"INFO" | b"info")) => {
                for (sub, data) in chunks(body, 4, false, None) {
                    if let Some(value) = text(data) {
                        let key = String::from_utf8_lossy(&sub).into_owned();
                        if !keep(&mut metadata.info, (key, value)) {
                            break;
                        }
                    }
                }
            }
            b"bext" if body.len() >= 346 => metadata.broadcast = Some(read_bext(body)),
            b"acid" if body.len() >= 24 => {
                let flags = u32le(body, 0);
                let root = u16le(body, 4);
                metadata.loop_info = Some(LoopInfo {
                    one_shot: flags & ACID_ONE_SHOT != 0,
                    root_note: (flags & ACID_ROOT_SET != 0 && root <= 127).then_some(root as u8),
                    beats: u32le(body, 12),
                    denominator: u16le(body, 16),
                    numerator: u16le(body, 18),
                    tempo: Some(f32::from_bits(u32le(body, 20)))
                        .filter(|tempo| tempo.is_finite() && *tempo > 0.0)
                        .unwrap_or(0.0),
                    stretch: flags & ACID_STRETCH != 0,
                    disk_based: flags & ACID_DISK_BASED != 0,
                });
            }
            b"iXML" => metadata.ixml = text(body),
            b"axml" => metadata.axml = text(body),
            _ => {}
        }
    }
    // smpl's tuning is finer, but can't go below the root key; inst's can.
    metadata.fine_tune_cents = match (smpl_tune, inst) {
        (_, Some((_, detune))) if detune < 0 => f32::from(detune),
        (Some(tune), _) => tune,
        (None, Some((_, detune))) => f32::from(detune),
        (None, None) => 0.0,
    };
    if metadata.root_key.is_none() {
        metadata.root_key = inst.map(|(key, _)| key).filter(|key| *key <= 127);
    }
    let labels = first_by_id(labels);
    let notes = first_by_id(notes);
    let lengths = first_by_id(lengths);
    metadata.cues = cues
        .into_iter()
        .map(|(id, position)| Cue {
            position,
            label: labels.get(&id).cloned(),
            note: notes.get(&id).cloned(),
            length: lengths.get(&id).copied().unwrap_or(0),
        })
        .collect();
    metadata
}

fn read_bext(body: &[u8]) -> BroadcastWav {
    let field = |range: std::ops::Range<usize>| text(&body[range]).unwrap_or_default();
    let version = u16le(body, 346);
    let mut bext = BroadcastWav {
        description: field(0..256),
        originator: field(256..288),
        originator_reference: field(288..320),
        origination_date: field(320..330),
        origination_time: field(330..338),
        time_reference: u64le(body, 338),
        version,
        // Not trimmed: each coding history line ends with CR/LF.
        coding_history: body.get(BEXT_LEN..).map_or_else(String::new, |history| {
            let end = history
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(history.len());
            String::from_utf8_lossy(&history[..end]).into_owned()
        }),
        ..BroadcastWav::default()
    };
    if version >= 1
        && let Some(umid) = body.get(348..412)
        && umid.iter().any(|&b| b != 0)
    {
        let mut copy = [0u8; 64];
        copy.copy_from_slice(umid);
        bext.umid = Some(copy);
    }
    if version >= 2 && body.len() >= 422 {
        let loudness = |at: usize| {
            let value = u16le(body, at) as i16;
            (value != NO_LOUDNESS).then_some(f32::from(value) / 100.0)
        };
        bext.loudness_value = loudness(412);
        bext.loudness_range = loudness(414);
        bext.max_true_peak = loudness(416);
        bext.max_momentary_loudness = loudness(418);
        bext.max_short_term_loudness = loudness(420);
    }
    bext
}

fn write_bext(bext: &BroadcastWav) -> Vec<u8> {
    let mut body = vec![0u8; BEXT_LEN];
    let put = |body: &mut [u8], range: std::ops::Range<usize>, text: &str| {
        let field = &mut body[range];
        let bytes = text.as_bytes();
        let len = bytes.len().min(field.len());
        field[..len].copy_from_slice(&bytes[..len]);
    };
    put(&mut body, 0..256, &bext.description);
    put(&mut body, 256..288, &bext.originator);
    put(&mut body, 288..320, &bext.originator_reference);
    put(&mut body, 320..330, &bext.origination_date);
    put(&mut body, 330..338, &bext.origination_time);
    body[338..346].copy_from_slice(&bext.time_reference.to_le_bytes());
    let loudness = [
        bext.loudness_value,
        bext.loudness_range,
        bext.max_true_peak,
        bext.max_momentary_loudness,
        bext.max_short_term_loudness,
    ];
    let version = if loudness.iter().any(Option::is_some) {
        bext.version.max(2)
    } else if bext.umid.is_some() {
        bext.version.max(1)
    } else {
        bext.version
    };
    body[346..348].copy_from_slice(&version.to_le_bytes());
    if let Some(umid) = &bext.umid {
        body[348..412].copy_from_slice(umid);
    }
    if version >= 2 {
        for (index, value) in loudness.into_iter().enumerate() {
            let stored = value.map_or(NO_LOUDNESS, |value| {
                (value * 100.0).round().clamp(-32_767.0, 32_766.0) as i16
            });
            let at = 412 + index * 2;
            body[at..at + 2].copy_from_slice(&stored.to_le_bytes());
        }
    }
    body.extend_from_slice(bext.coding_history.as_bytes());
    body
}

/// The WAV chunks for `metadata`: those that go before the audio (`bext`, `iXML`,
/// `axml`, `LIST`/`INFO`, `inst`, `acid`) and those after it (`smpl`, `cue `, the
/// `adtl` list).
pub(crate) fn wav_chunks(metadata: &Metadata, sample_rate: u32) -> (Vec<u8>, Vec<u8>) {
    let mut before = Vec::new();
    if let Some(bext) = &metadata.broadcast {
        push_chunk(&mut before, b"bext", &write_bext(bext), false);
    }
    for (id, xml) in [(b"iXML", &metadata.ixml), (b"axml", &metadata.axml)] {
        if let Some(xml) = xml {
            push_chunk(&mut before, id, xml.as_bytes(), false);
        }
    }
    let mut info = b"INFO".to_vec();
    for (key, value) in &metadata.info {
        if let Ok(id) = <[u8; 4]>::try_from(key.as_bytes()) {
            let mut text = value.as_bytes().to_vec();
            text.push(0);
            push_chunk(&mut info, &id, &text, false);
        }
    }
    if info.len() > 4 {
        push_chunk(&mut before, b"LIST", &info, false);
    }
    if let Some(instrument) = &metadata.instrument {
        let detune = metadata.fine_tune_cents.clamp(-50.0, 50.0).round() as i8;
        push_chunk(
            &mut before,
            b"inst",
            &[
                metadata.root_key.unwrap_or(super::DEFAULT_ROOT_KEY),
                detune as u8,
                instrument.gain_db.clamp(-128, 127) as i8 as u8,
                instrument.low_note,
                instrument.high_note,
                instrument.low_velocity,
                instrument.high_velocity,
            ],
            false,
        );
    }
    if let Some(info) = &metadata.loop_info {
        let mut flags = 0;
        for (on, flag) in [
            (info.one_shot, ACID_ONE_SHOT),
            (info.root_note.is_some(), ACID_ROOT_SET),
            (info.stretch, ACID_STRETCH),
            (info.disk_based, ACID_DISK_BASED),
        ] {
            if on {
                flags |= flag;
            }
        }
        let mut acid = Vec::with_capacity(24);
        acid.extend_from_slice(&flags.to_le_bytes());
        acid.extend_from_slice(&u16::from(info.root_note.unwrap_or(0)).to_le_bytes());
        acid.extend_from_slice(&[0; 6]);
        acid.extend_from_slice(&info.beats.to_le_bytes());
        acid.extend_from_slice(&info.denominator.to_le_bytes());
        acid.extend_from_slice(&info.numerator.to_le_bytes());
        acid.extend_from_slice(&info.tempo.to_le_bytes());
        push_chunk(&mut before, b"acid", &acid, false);
    }

    let mut after = Vec::new();
    if metadata.root_key.is_some() || !metadata.loops.is_empty() {
        push_chunk(&mut after, b"smpl", &smpl(metadata, sample_rate), false);
    }
    if !metadata.cues.is_empty() {
        let mut cue = Vec::new();
        cue.extend_from_slice(&(metadata.cues.len() as u32).to_le_bytes());
        let mut list = b"adtl".to_vec();
        for (index, point) in metadata.cues.iter().enumerate() {
            let id = index as u32 + 1;
            let position = point.position.min(u64::from(u32::MAX)) as u32;
            cue.extend_from_slice(&id.to_le_bytes());
            cue.extend_from_slice(&position.to_le_bytes());
            cue.extend_from_slice(b"data");
            cue.extend_from_slice(&[0; 8]);
            cue.extend_from_slice(&position.to_le_bytes());
            for (sub, text) in [(b"labl", &point.label), (b"note", &point.note)] {
                if let Some(text) = text {
                    let mut body = id.to_le_bytes().to_vec();
                    body.extend_from_slice(text.as_bytes());
                    body.push(0);
                    push_chunk(&mut list, sub, &body, false);
                }
            }
            if point.length > 0 {
                let mut ltxt = id.to_le_bytes().to_vec();
                let length = point.length.min(u64::from(u32::MAX)) as u32;
                ltxt.extend_from_slice(&length.to_le_bytes());
                ltxt.extend_from_slice(b"rgn ");
                ltxt.extend_from_slice(&[0; 8]); // country, language, dialect, code page
                push_chunk(&mut list, b"ltxt", &ltxt, false);
            }
        }
        push_chunk(&mut after, b"cue ", &cue, false);
        if list.len() > 4 {
            push_chunk(&mut after, b"LIST", &list, false);
        }
    }
    (before, after)
}

fn smpl(metadata: &Metadata, sample_rate: u32) -> Vec<u8> {
    let mut smpl = Vec::new();
    let period = (1e9 / f64::from(sample_rate.max(1))).round() as u32;
    let fraction = (f64::from(metadata.fine_tune_cents.clamp(0.0, 99.99)) / 100.0
        * PITCH_FRACTION_STEPS) as u32;
    for value in [
        0,
        0,
        period,
        u32::from(metadata.root_key.unwrap_or(super::DEFAULT_ROOT_KEY)),
        fraction,
        0,
        0,
    ] {
        smpl.extend_from_slice(&value.to_le_bytes());
    }
    smpl.extend_from_slice(&(metadata.loops.len() as u32).to_le_bytes());
    smpl.extend_from_slice(&0u32.to_le_bytes());
    for (index, sample_loop) in metadata.loops.iter().enumerate() {
        let kind = match sample_loop.kind {
            LoopKind::Forward => 0u32,
            LoopKind::PingPong => 1,
            LoopKind::Backward => 2,
        };
        let start = sample_loop.start.min(u64::from(u32::MAX)) as u32;
        let last = sample_loop
            .end
            .saturating_sub(1)
            .max(sample_loop.start)
            .min(u64::from(u32::MAX)) as u32;
        for value in [index as u32, kind, start, last, 0, sample_loop.play_count] {
            smpl.extend_from_slice(&value.to_le_bytes());
        }
    }
    smpl
}
