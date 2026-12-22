//! The fuzz targets' bodies: the readers that take bytes from outside the plugin. Each runs
//! under cargo-fuzz (`fuzz_targets/`) and, briefly, as a bolero test in `cargo test`
//! (`tests/targets.rs`), which also runs every checked-in seed.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use nova_audio_io::{
    AiffWriter, AlacDepth, AudioFile, AudioStream, AudioWriter, CafWriter, FlacDepth, FlacOptions,
    MappedReader, Metadata, StreamingReader, SubsectionReader, WavFormat, WavWriter,
};
use nova_export::PluginExport;
use nova_export::ableton::{self, TemplateKind, Templates};
use nova_host_kit::snapshot::HostSnapshot;
use nova_midi::ci::{
    self, DeviceInfo, Initiator, InitiatorEvent, Message, Muid, Property, PropertyStatus,
    Responder, ResponderEvent, category,
};
use nova_osc::{OscPacket, OscPacketRef};
use nova_params::state::{MigrationError, apply_params, parse};
use nova_params::{ParamKind, ParamSpec, ParamStore};
use nova_webview::ui_archive::UiArchive;

const HINTS: [Option<&str>; 10] = [
    None,
    Some("wav"),
    Some("rf64"),
    Some("aiff"),
    Some("caf"),
    Some("flac"),
    Some("m4a"),
    Some("mp3"),
    Some("ogg"),
    Some("opus"),
];

/// Whole-file decoding (`load_from_memory`): WAV, RF64, AIFF, CAF, MP4, Ogg, Opus and
/// everything else the probe recognises, then Nova's own MP4 walk and RF64 reader again
/// with no panic guard around them. The input is the file as it is, so any audio file is
/// a seed; its last byte also picks the extension hint.
pub fn audio_load(data: &[u8]) {
    let Some(&hint) = data.last() else {
        return;
    };
    let hint = HINTS[usize::from(hint) % HINTS.len()];
    let _ = nova_audio_io::load_from_memory(data.to_vec(), hint);
    // `load_from_memory` reports a panic under the probe as a damaged file, which is
    // right for symphonia's and would hide Nova's.
    nova_audio_io::unguarded::read_mp4(data.to_vec());
    nova_audio_io::unguarded::read_rf64(data.to_vec());
}

/// A file in the temporary folder, removed when dropped.
struct ScratchFile(PathBuf);

impl AsRef<Path> for ScratchFile {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        // A target that panicked on the file leaves it for the temp folder's cleanup.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A file in the temporary folder holding `data`, for the readers that take paths. One
/// per target and thread, so parallel runs don't share it.
fn scratch_file(target: &str, data: &[u8]) -> Option<ScratchFile> {
    let path = std::env::temp_dir().join(format!(
        "nova-fuzz-{target}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, data).ok()?;
    Some(ScratchFile(path))
}

/// Frames the stream target reads at a time, and the most it reads after a seek: a few
/// bytes of FLAC can declare hours of silence.
const STREAM_BLOCK: usize = 1024;
const STREAM_BLOCKS: usize = 8;

/// Chunked decoding (`AudioStream`): reading, seeking forwards, backwards and past the
/// end, level scans in both directions, and a subsection of the file.
pub fn audio_stream(data: &[u8]) {
    let Some(path) = scratch_file("stream", data) else {
        return;
    };
    let Ok(mut stream) = AudioStream::open(&path) else {
        return;
    };
    let channels = stream.channel_count();
    let mut block = vec![vec![0.0f32; STREAM_BLOCK]; channels];
    let mut read_some = |stream: &mut AudioStream| {
        for _ in 0..STREAM_BLOCKS {
            match stream.read(&mut block) {
                Ok(frames) if frames == STREAM_BLOCK => {}
                _ => break,
            }
        }
    };
    read_some(&mut stream);
    let reached = stream.position();
    let end = stream.frames().unwrap_or(reached);
    for target in [reached / 2, 0, end.saturating_sub(1), end, u64::MAX, 1] {
        if stream.seek(target).is_ok() {
            read_some(&mut stream);
        }
    }
    let span = (STREAM_BLOCK * STREAM_BLOCKS) as u64;
    let _ = stream.read_max_levels(reached / 2, span);
    let _ = stream.search_for_level(reached, -(span as i64), 0.0, 1.0, 4);
    let _ = stream.search_for_level(0, span as i64, 0.5, 1.0, 2);
    if let Ok(mut part) = SubsectionReader::new(stream, reached / 3, span) {
        let mut block = vec![vec![0.0f32; STREAM_BLOCK]; part.channel_count()];
        let _ = part.read(&mut block);
        let _ = part.seek(part.frames());
        let _ = part.read(&mut block);
    }
}

/// The most frames the encoder target writes: enough for several blocks at every block
/// size it picks.
const ENCODE_FRAMES: usize = 1 << 14;

/// Nova's FLAC and Apple Lossless encoders: whatever 16-bit audio the input spells, at
/// the channel count, rate, depth, level and block size its first bytes pick, must come
/// back sample for sample through the decoder.
pub fn audio_encode(data: &[u8]) {
    let Some((&[shape, tuning], samples)) = data.split_first_chunk::<2>() else {
        return;
    };
    let channel_count = 1 + usize::from(shape % 8);
    let sample_rate = [8_000, 22_050, 44_100, 48_000, 96_000, 192_000][usize::from(shape / 8) % 6];
    let frames = (samples.len() / 2 / channel_count).min(ENCODE_FRAMES);
    if frames == 0 {
        return;
    }
    let mut channels = vec![Vec::with_capacity(frames); channel_count];
    for (index, pair) in samples
        .chunks_exact(2)
        .take(frames * channel_count)
        .enumerate()
    {
        let sample = i16::from_le_bytes([pair[0], pair[1]]);
        channels[index % channel_count].push(f32::from(sample) / 32_768.0);
    }
    let file = AudioFile {
        channels,
        sample_rate,
    };
    let Some(path) = scratch_file("encode", &[]) else {
        return;
    };
    let wide = tuning & 0x80 != 0;

    let options = FlacOptions {
        level: tuning % 9,
        block_size: [16, 192, 1152, 4096][usize::from(tuning / 9) % 4],
    };
    let depth = if wide {
        FlacDepth::Bits24
    } else {
        FlacDepth::Bits16 { dither: false }
    };
    nova_audio_io::write_flac_with(&path, &file, depth, &Metadata::default(), options)
        .expect("FLAC holds every shape picked here");
    let decoded = nova_audio_io::load(&path).expect("Nova's FLAC decodes");
    assert!(decoded == file, "FLAC changed the audio");

    let depth = if wide {
        AlacDepth::Bits24
    } else {
        AlacDepth::Bits16 { dither: false }
    };
    nova_audio_io::write_alac(&path, &file, depth).expect("ALAC holds every shape picked here");
    let decoded = nova_audio_io::load(&path).expect("Nova's ALAC decodes");
    assert!(decoded == file, "ALAC changed the audio");
}

/// `MappedReader`'s WAV/RF64/AIFF header checks and its bounds on reads: a read never
/// returns more frames than the file has left, and a sample outside the file is silence.
/// It maps files only, so each input goes through a file in the temporary folder.
pub fn audio_mapped(data: &[u8]) {
    let Some(path) = scratch_file("mapped", data) else {
        return;
    };
    if let Ok(reader) = MappedReader::open(&path) {
        let frames = reader.frames();
        let channels = reader.channel_count();
        let mut out = vec![vec![0.0f32; 64]; channels];
        assert_eq!(reader.read(0, &mut out) as u64, frames.min(64));
        assert_eq!(
            reader.read(frames.saturating_sub(8), &mut out) as u64,
            frames.min(8)
        );
        assert_eq!(reader.read(frames, &mut out), 0);
        let levels = reader.read_max_levels(0, frames.saturating_add(16));
        assert_eq!(levels.len(), channels);
        assert_eq!(reader.sample(channels, 0), 0.0);
        assert_eq!(reader.sample(0, frames), 0.0);
    }
}

/// Read-ahead decoding (`StreamingReader`) of whatever the input is: its worker ends the
/// stream or reports an error, and the reader can seek and be dropped at any point
/// without waiting on it for long.
pub fn audio_streaming(data: &[u8]) {
    let Some(path) = scratch_file("streaming", data) else {
        return;
    };
    let Ok(mut reader) = StreamingReader::open(&path, 4 * STREAM_BLOCK) else {
        return;
    };
    let mut block = vec![vec![0.0f32; STREAM_BLOCK]; reader.channel_count()];
    for attempt in 0..4 {
        let frames = reader.read(&mut block);
        assert!(frames <= STREAM_BLOCK);
        if attempt == 1 {
            reader.seek(reader.position() / 2);
        }
    }
}

/// The block writers (`WavWriter`, `AiffWriter`, `CafWriter`): whatever 16-bit audio the
/// input spells, written at the channel count, depth and block length its first bytes
/// pick with a flush part-way, must come back sample for sample (every depth from 16
/// bits up holds a 16-bit sample exactly).
pub fn audio_write(data: &[u8]) {
    let Some((&[shape, block], samples)) = data.split_first_chunk::<2>() else {
        return;
    };
    let channel_count = 1 + usize::from(shape % 4);
    let format = [
        WavFormat::Pcm16 { dither: false },
        WavFormat::Pcm24,
        WavFormat::Pcm32,
        WavFormat::Float32,
    ][usize::from(shape / 4) % 4];
    let frames = (samples.len() / 2 / channel_count).min(ENCODE_FRAMES);
    if frames == 0 {
        return;
    }
    let mut channels = vec![Vec::with_capacity(frames); channel_count];
    for (index, pair) in samples
        .chunks_exact(2)
        .take(frames * channel_count)
        .enumerate()
    {
        let sample = i16::from_le_bytes([pair[0], pair[1]]);
        channels[index % channel_count].push(f32::from(sample) / 32_768.0);
    }
    let file = AudioFile {
        channels,
        sample_rate: 48_000,
    };
    let Some(path) = scratch_file("write", &[]) else {
        return;
    };
    let none = Metadata::default();
    let (name, mut writer): (&str, Box<dyn AudioWriter>) = match shape / 16 % 3 {
        0 => (
            "WAV",
            Box::new(
                WavWriter::create(&path, channel_count, 48_000, format).expect("a WAV is created"),
            ),
        ),
        1 => (
            "AIFF",
            Box::new(
                AiffWriter::create(&path, channel_count, 48_000, format, &none)
                    .expect("an AIFF is created"),
            ),
        ),
        _ => (
            "CAF",
            Box::new(
                CafWriter::create(&path, channel_count, 48_000, format, &none)
                    .expect("a CAF is created"),
            ),
        ),
    };
    let block = 1 + usize::from(block) * 7;
    let mut start = 0;
    while start < frames {
        let end = frames.min(start + block);
        let slices: Vec<&[f32]> = file.channels.iter().map(|c| &c[start..end]).collect();
        writer.write_block(&slices).expect("a block is written");
        if start == 0 {
            writer.flush().expect("a flush succeeds");
        }
        start = end;
    }
    let written = writer.finish_boxed().expect("the file is finished");
    assert_eq!(written, frames as u64, "{name}");
    let decoded = nova_audio_io::load(&path).expect("a written file decodes");
    assert!(decoded == file, "{name} changed the audio");
}

/// WAV, RF64, AIFF and CAF metadata chunks (`metadata::parse`): loops, cues, regions, text
/// tags, `bext`, `iXML`, `acid`, `inst`. Each list stays within the per-file limit however
/// the input spreads it over chunks, which also bounds the work of matching labels and
/// notes to cues.
pub fn audio_metadata(data: &[u8]) {
    use nova_audio_io::metadata::{MAX_MARKERS, parse};
    let metadata = parse(data);
    assert!(metadata.cues.len() <= MAX_MARKERS, "cues past the limit");
    assert!(metadata.loops.len() <= MAX_MARKERS, "loops past the limit");
    assert!(metadata.info.len() <= MAX_MARKERS, "tags past the limit");
}

/// The device the MIDI-CI target runs, and the one it has already met.
const CI_DEVICE: Muid = Muid::new(0x1111);
const CI_PEER: Muid = Muid::new(0x2222);
/// Property data the target's initiator keeps per reply or update: small, so an input
/// reaches it.
const CI_PROPERTY_LIMIT: usize = 64;

/// `message` from the peer to the device, as SysEx.
fn ci_from_peer(message: Message<'_>) -> Vec<u8> {
    let header = ci::Header {
        address: ci::Address::FunctionBlock,
        version: ci::VERSION,
        source: CI_PEER,
        destination: CI_DEVICE,
    };
    let mut bytes = Vec::new();
    ci::encode(header, &message, &mut bytes).expect("a short message encodes");
    bytes
}

/// MIDI-CI SysEx: the parser, profile lists, splitting a buffer into messages, and a
/// device running a responder and an initiator under one MUID (0x1111), handling each
/// message of the input and the input whole. The initiator has discovered a peer
/// (0x2222), has a get in flight to it (request ID 1) and holds a subscription with it
/// (`sub1`), so replies and updates from that peer are put together from their chunks,
/// against a 64-byte property limit. What the device answers parses, and no property data
/// it reports is over the limit.
pub fn midi_ci(data: &[u8]) {
    for piece in ci::split(data) {
        if let Ok((_, Message::ProfileInquiryReply { enabled, disabled })) = ci::parse(piece) {
            let _ = enabled.iter().count() + disabled.iter().count();
        }
    }
    let mut responder = Responder::new(
        CI_DEVICE,
        DeviceInfo::default(),
        &[[0x7e, 0x31, 0x00, 0x01, 0x01]],
    )
    .with_process_inquiry(nova_midi::state::Protocol::Midi1)
    .with_properties(&["DeviceInfo", "ChannelList", "X-Patch"]);
    let mut initiator = Initiator::new(
        CI_DEVICE,
        DeviceInfo::default(),
        category::PROPERTY_EXCHANGE,
    )
    .with_property_limit(CI_PROPERTY_LIMIT);

    let mut sent = Vec::new();
    let discovered = ci_from_peer(Message::DiscoveryReply {
        device: DeviceInfo::default(),
        categories: category::PROPERTY_EXCHANGE,
        max_sysex: 512,
        output_path: 0,
        function_block: 0x7f,
    });
    let _ = initiator.handle(&discovered, &mut sent);
    let get = initiator.get(CI_PEER, "X-Patch", &mut sent);
    assert_eq!(get, Some(1), "the seeds answer request 1");
    let subscribe = initiator
        .subscribe(CI_PEER, "X-Meter", &mut sent)
        .expect("a new initiator has a free slot");
    let subscribed = ci_from_peer(Message::PropertySubscribeReply(Property {
        request_id: subscribe,
        header: br#"{"status":200,"subscribeId":"sub1"}"#,
        chunks: 1,
        chunk: 1,
        data: &[],
    }));
    let _ = initiator.handle(&subscribed, &mut sent);

    /// What the plugin behind the responder has to answer.
    enum Asked {
        Get(ci::PropertyRequest),
        Set(ci::PropertyRequest),
        Report(ci::ReportRequest),
    }
    let state = nova_midi::state::MidiState::new(0);
    for message in ci::split(data).chain([data]) {
        let mut answers = Vec::new();
        let events = ci::handle_both(&mut responder, &mut initiator, message, &mut answers);
        match events.initiator {
            Some(InitiatorEvent::GetReply(reply)) => {
                assert!(
                    reply.data.len() <= CI_PROPERTY_LIMIT,
                    "a reply past the limit"
                );
            }
            Some(InitiatorEvent::SubscriptionUpdate { data, .. }) => {
                assert!(data.len() <= CI_PROPERTY_LIMIT, "an update past the limit");
            }
            _ => {}
        }
        let asked = match events.responder {
            Some(ResponderEvent::PropertyGet { request, .. }) => Some(Asked::Get(request)),
            Some(ResponderEvent::PropertySet { request, .. }) => Some(Asked::Set(request)),
            Some(ResponderEvent::MidiReport(request)) => Some(Asked::Report(request)),
            _ => None,
        };
        match asked {
            Some(Asked::Get(request)) => {
                responder.reply_get(request, PropertyStatus::OK, b"{}", &mut answers);
            }
            Some(Asked::Set(request)) => {
                responder.reply_set(request, PropertyStatus::OK, &mut answers);
            }
            Some(Asked::Report(request)) => responder.midi_report(request, &state, |_| {}),
            None => {}
        }
        for answer in ci::split(&answers) {
            assert!(ci::parse(answer).is_ok(), "an answer that doesn't parse");
        }
    }
}

/// Universal MIDI Packets from a device or a host: the input as big-endian words through
/// the packet splitter and every reader of packets (SysEx7 and SysEx8 joining, flex data,
/// stream messages and their text, the MIDI 2.0 parser and both translations, the MIDI
/// state), then as a MIDI 1.0 byte stream into packets. Joined messages stay within
/// their readers' limits, and the byte stream reader makes whole packets.
pub fn midi_ump(data: &[u8]) {
    use nova_midi::ump::{
        self, BytestreamToUmp, MessageType, Utility,
        flex::FlexReader,
        midi2,
        stream::{StreamMessage, TextCollector},
        sysex::UmpToBytestream,
        sysex8::Sysex8Joiner,
        translate::{Midi1ToMidi2, midi2_to_midi1_messages},
    };
    const MAX_BYTES: usize = 256;
    let words: Vec<u32> = data
        .chunks_exact(4)
        .map(|word| u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
        .collect();
    let mut to_bytes = UmpToBytestream::new(MAX_BYTES);
    let mut sysex8 = Sysex8Joiner::new(2, MAX_BYTES);
    let mut flex = FlexReader::new(MAX_BYTES);
    let mut text = TextCollector::default();
    let mut translator = Midi1ToMidi2::new(0);
    let mut state = nova_midi::state::MidiState::new(0);
    for packet in ump::packets(&words) {
        assert_eq!(packet.len(), MessageType::of(packet[0]).words());
        to_bytes.feed(packet, |message| {
            assert!(message.len() <= MAX_BYTES, "a SysEx past the limit");
        });
        state.feed_ump(packet);
        let _ = Utility::parse(packet[0]);
        translator.translate_ump(packet[0], |_| {});
        if let [word0, word1] = *packet {
            let _ = midi2::parse([word0, word1]);
            midi2_to_midi1_messages([word0, word1], |_| {});
        }
        if let [word0, word1, word2, word3] = *packet {
            let packet = [word0, word1, word2, word3];
            sysex8.feed(packet, |_, _, message| {
                assert!(message.len() <= MAX_BYTES, "a SysEx8 past the limit");
            });
            let _ = flex.feed(packet);
            match StreamMessage::parse(packet) {
                Some(
                    StreamMessage::EndpointName(part)
                    | StreamMessage::ProductInstanceId(part)
                    | StreamMessage::FunctionBlockName { part, .. },
                ) => {
                    let _ = text.feed(part);
                }
                Some(message) => {
                    let _ = message.packet();
                }
                None => {}
            }
        }
    }
    let mut from_bytes = BytestreamToUmp::new(0);
    for &byte in data {
        from_bytes.feed(byte, |packet| {
            assert_eq!(packet.len(), MessageType::of(packet[0]).words());
        });
    }
}

/// A Standard MIDI File as a user hands one over: the parser, everything computed from
/// the result (tempo maps, timed messages, paired notes), and the writer. A file that
/// parses must come back from the writer as the same division, ticks and events.
pub fn midi_file(data: &[u8]) {
    use nova_midi::file::MidiFile;
    let Ok(file) = MidiFile::parse(data) else {
        return;
    };
    let _ = file.messages();
    for track in 0..file.tracks.len() {
        let _ = file.notes(track);
        let _ = file.track_tempo_map(track);
    }
    let reread = MidiFile::parse(&file.to_bytes()).expect("a written file parses");
    assert_eq!(reread.division, file.division);
    assert_eq!(reread.tracks, file.tracks);
}

/// OSC packets as the receiver gets them: the borrowing parser, walking every message and
/// argument, pattern matching, and the owning decoder. The two parsers accept the same
/// packets, and a decoded packet that encodes again decodes to itself.
pub fn osc_decode(data: &[u8]) {
    let borrowed = OscPacketRef::parse(data);
    if let Ok(packet) = &borrowed {
        packet.for_each_message(&mut |_, message| {
            let _ = message.args().count();
            let _ = message.matches("/a/*/c");
        });
    }
    let owned = OscPacket::decode(data);
    assert_eq!(borrowed.is_ok(), owned.is_ok(), "the parsers disagree");
    if let Ok(packet) = owned
        && let Ok(bytes) = packet.encode()
    {
        let again = OscPacket::decode(&bytes).expect("an encoded packet decodes");
        // Compared as bytes: a NaN argument is never equal to itself.
        assert!(
            again.encode().as_deref() == Ok(&bytes[..]),
            "re-encoding changed the packet"
        );
    }
}

/// OSC address patterns from the network against a receiver's address: the input up to
/// its first zero byte is the pattern, the rest the address. A pattern without wildcards
/// matches only itself, and an address always matches itself.
pub fn osc_pattern(data: &[u8]) {
    use nova_osc::pattern::{has_wildcards, is_valid_address, matches};
    let split = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let pattern = String::from_utf8_lossy(&data[..split]);
    let address = String::from_utf8_lossy(data.get(split + 1..).unwrap_or_default());
    let matched = matches(&pattern, &address);
    if !has_wildcards(&pattern) {
        assert_eq!(matched, pattern.starts_with('/') && pattern == address);
    }
    if is_valid_address(&address) {
        assert!(matches(&address, &address));
    }
}

/// A `.vstpreset` chunk list (`vstpreset::parse`): every chunk it returns lies inside the
/// file, and it returns no more entries than the file has room to list.
pub fn vstpreset(data: &[u8]) {
    if let Some(file) = nova_export::vstpreset::parse(data) {
        assert!(file.chunks.len() <= data.len() / 20);
        for (id, chunk) in &file.chunks {
            assert!(chunk.len() <= data.len());
            let _ = file.chunk(*id);
        }
    }
}

/// The exporters' test plugin (`crates/nova_export/tests/fixtures/plugin`): two presets
/// and a page of macros to substitute into a template.
fn export_plugin() -> &'static PluginExport {
    static PLUGIN: OnceLock<PluginExport> = OnceLock::new();
    PLUGIN.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/nova_export/tests/fixtures/plugin");
        PluginExport::load(&dir)
            .expect("the exporters' test plugin loads")
            .remove(0)
    })
}

/// An Ableton template as `nova export ableton` takes it: read (gzip or plain XML, of
/// any size the input claims to unpack to), then rendered as a Rack and as a device
/// preset. A template that renders is one Live's own files would be, so what comes out
/// renders again.
pub fn ableton_template(data: &[u8]) {
    let Some(path) = scratch_file("template", data) else {
        return;
    };
    let Ok(xml) = ableton::read_template(path.as_ref()) else {
        return;
    };
    assert!(xml.len() <= ableton::MAX_TEMPLATE_BYTES);
    let plugin = export_plugin();
    let preset = &plugin.presets[0];
    for kind in [TemplateKind::Rack, TemplateKind::Device] {
        let render =
            |xml: &str| ableton::render(xml, plugin, preset, kind, Templates::AllowTestFixture);
        if let Ok(rendered) = render(&xml) {
            render(&rendered).expect("a rendered template is itself a template");
        }
    }
}

static PARAMS: &[ParamSpec] = &[
    ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
    ParamSpec {
        choices: &["Saw", "Square", "Sine"],
        choice_keys: &["saw", "square", "sine"],
        ..ParamSpec::new("wave", ParamKind::Choice, 0.0, 2.0, 0.0)
    },
    ParamSpec::new("bypass", ParamKind::Bool, 0.0, 1.0, 0.0),
];

/// A migration like a plugin's: renames a key on the way from version 1 to 2.
fn migrate(from: u32, chunk: &mut serde_json::Value) -> Result<(), MigrationError> {
    if from == 1
        && let Some(params) = chunk.get_mut("params").and_then(|p| p.as_object_mut())
        && let Some(level) = params.remove("level")
    {
        params.insert("gain".into(), level);
    }
    Ok(())
}

/// Loading saved plugin state: the compressed header, the JSON chunk, the version-0 path a
/// plugin's migration sees, and applying the result to parameters (`state::parse` then
/// `apply_params`, the path `nova_plugin` takes for a host session or a preset).
pub fn state_load(data: &[u8]) {
    let store = ParamStore::new(PARAMS);
    if let Ok(chunk) = parse(data, "com.fuzz.plugin", 2, &migrate) {
        apply_params(&store, &chunk);
        for (index, spec) in PARAMS.iter().enumerate() {
            let value = store.get_at(index);
            assert!(value.is_finite() && (spec.min..=spec.max).contains(&value));
        }
    }
}

/// A hosting plugin's saved state as a project hands it over (`HostSnapshot::decode`).
/// Whatever it accepts must save as a state it accepts again, unchanged from then on.
pub fn host_snapshot(data: &[u8]) {
    if let Ok(snapshot) = HostSnapshot::decode(data) {
        let saved = snapshot.encode();
        let reloaded = HostSnapshot::decode(&saved).expect("a saved state loads");
        assert!(
            reloaded.encode() == saved,
            "saving a loaded state changed it"
        );
    }
}

/// The embedded editor bundle reader: the central directory, then every entry it lists.
pub fn ui_archive(data: &[u8]) {
    if let Ok(archive) = UiArchive::new(data) {
        let names: Vec<String> = archive.names().map(str::to_owned).collect();
        for name in names {
            let _ = archive.read(&name);
        }
    }
}
