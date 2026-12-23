//! Decoding a whole file into memory: probing a source for its format, setting up the
//! decoder of its default track, and reading every packet into one buffer per channel,
//! within the limits a damaged or hostile file is held to.

use std::fs::File;
use std::ops::Range;
use std::path::Path;

use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::CODEC_ID_ALAC;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::FORMAT_ID_WAVE;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{MetadataOptions, StandardTag, Tag};
use symphonia::core::packet::Packet;

use crate::error::InFile;
#[cfg(feature = "opus")]
use crate::formats::{self, FileFormat};
use crate::metadata::{self, read_metadata};
#[cfg(feature = "opus")]
use crate::opus;
use crate::{AudioFile, AudioIoError, MAX_CHANNELS, MAX_SAMPLES, SAMPLE_RATES, rf64};

/// Most samples (frames × channels) a file's header may say one packet holds. Real files
/// stay far below: FLAC's largest block is 65,535 frames of up to 8 channels.
const MAX_PACKET_SAMPLES: u64 = 1 << 22;

/// Decodes an audio file. The format comes from its contents (the extension is a hint).
/// Files that decode to more than [`MAX_SAMPLES`] are refused.
///
/// # Errors
///
/// - [`ErrorKind::Io`](crate::ErrorKind::Io): the file couldn't be opened or read.
/// - [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported): a format or codec Nova
///   doesn't read, a rate outside [`SAMPLE_RATES`], or more than [`MAX_CHANNELS`].
/// - [`ErrorKind::Malformed`](crate::ErrorKind::Malformed): no audio track, no audio, or
///   a file damaged badly enough to stop the decoder (damaged packets are skipped).
/// - [`ErrorKind::TooLong`](crate::ErrorKind::TooLong): more than [`MAX_SAMPLES`].
pub fn load(path: impl AsRef<Path>) -> Result<AudioFile, AudioIoError> {
    load_limited(path, MAX_SAMPLES)
}

/// A probed file's default track, ready to decode.
pub(crate) struct Opened {
    pub(crate) format: Box<dyn FormatReader>,
    pub(crate) decoder: Box<dyn AudioDecoder>,
    pub(crate) track_id: u32,
    pub(crate) sample_rate: u32,
    /// The declared length (untrusted).
    pub(crate) frames: Option<u64>,
    /// The source's length in bytes; 0 when it can't say.
    pub(crate) byte_len: u64,
    /// Bits per sample of the source, when the format has them (PCM, FLAC, ALAC).
    pub(crate) bits_per_sample: Option<u32>,
    /// The codec's short name (`pcm_s16le`, `flac`, `alac`, `aac`, `mp3`, `vorbis`...).
    pub(crate) codec: &'static str,
    /// Text tags (ID3, Vorbis comments, MP4 atoms), named as
    /// [`Metadata::info`](crate::Metadata::info) ids.
    pub(crate) tags: Vec<(String, String)>,
}

impl Opened {
    /// Whether the reader can seek to an earlier frame, also once it has read to the
    /// end. The PCM readers work out a byte offset, so they can. In symphonia 0.6.1 the
    /// FLAC reader lands on the wrong frame after its last packet, the isomp4 reader
    /// fails every seek there ("no atom pending read") and the CAF reader does the same
    /// for codecs with a packet table ("invalid packet index"); MP3 and Ogg are
    /// untested. Those go back by opening the file again. A reader can be added here
    /// once `backward_seeks_reopen_only_the_files_that_need_it` passes with it listed
    /// as seeking in place.
    pub(crate) fn seeks_back_in_place(&self) -> bool {
        self.codec.starts_with("pcm_")
    }

    /// The track's next packet, passing over other tracks'. `None` at the end of the
    /// stream, or where the reader can't go on without a reset (a chained Ogg).
    pub(crate) fn next_packet(&mut self, name: &str) -> Result<Option<Packet>, AudioIoError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) | Err(SymphoniaError::ResetRequired) => return Ok(None),
                Err(SymphoniaError::IoError(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(AudioIoError::from(error).in_file(name)),
            };
            if packet.track_id == self.track_id {
                return Ok(Some(packet));
            }
        }
    }

    /// Decodes `packet`; `None` for a damaged one, which is skipped, as players do.
    /// Refuses audio without channels or with more than [`MAX_CHANNELS`].
    pub(crate) fn decode(
        &mut self,
        packet: &Packet,
        name: &str,
    ) -> Result<Option<GenericAudioBufferRef<'_>>, AudioIoError> {
        let decoded = match self.decoder.decode(packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) => return Ok(None),
            Err(error) => return Err(AudioIoError::from(error).in_file(name)),
        };
        let count = decoded.spec().channels().count();
        if count == 0 || count > MAX_CHANNELS {
            return Err(AudioIoError::unsupported(format!("{count} channels")).in_file(name));
        }
        Ok(Some(decoded))
    }
}

/// Probes `path` (the format comes from its contents; the extension is a hint) and sets
/// up a decoder for its default track. Refuses rates outside [`SAMPLE_RATES`].
pub(crate) fn open_track(path: &Path) -> Result<Opened, AudioIoError> {
    let file = File::open(path).in_file(path.display())?;
    let extension = path.extension().and_then(|extension| extension.to_str());
    let mut opened = open_source(Box::new(file), extension, &path.display().to_string())?;
    // symphonia 0.6.1's WAV reader parses the `LIST`/`INFO` chunk but drops it, and the
    // RF64 reader doesn't read one: Nova's metadata reader has them. Tags are extras, so
    // a file whose metadata chunks are damaged still opens, without them.
    let format = opened.format.format_info().format;
    if (format == FORMAT_ID_WAVE || format == rf64::RF64_FORMAT_INFO.format)
        && let Ok(metadata) = read_metadata(path)
    {
        opened.tags = metadata.info;
        opened.tags.truncate(metadata::MAX_MARKERS);
    }
    Ok(opened)
}

/// Runs a decoder over untrusted bytes, turning a panic into an error naming the file.
///
/// The decoders (symphonia, the Opus decoder) can panic on damaged headers and packets:
/// arithmetic overflow, unchecked indexing (tests/malformed_input.rs finds them). A
/// plugin loading a user's file must get an error back, not a panic unwinding into the
/// host. Catching costs nothing until something panics.
///
/// This works only where panics unwind (`panic = "unwind"`, the default): under
/// `panic = "abort"` a decoder's panic still ends the process. The guard also covers
/// Nova's own readers when they run inside a decoder's probe; [`unguarded`] runs those
/// without it, so their bugs don't pass as damaged files.
pub(crate) fn guard_decoder<T>(
    name: &str,
    run: impl FnOnce() -> Result<T, AudioIoError>,
) -> Result<T, AudioIoError> {
    caught(run).unwrap_or_else(|| Err(AudioIoError::damaged(name)))
}

/// `run`'s result, or `None` if it panicked. The one place a decoder's panic is caught.
pub(crate) fn caught<T>(run: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).ok()
}

/// Nova's own container readers with no panic guard, for tests and fuzz targets.
///
/// [`load_from_memory`] catches a panic anywhere under the probe and reports a damaged
/// file, which is right for a plugin and wrong for finding bugs in Nova's MP4 walk and
/// RF64 reader. These run that code directly; a panic here is a bug in Nova.
#[doc(hidden)]
pub mod unguarded {
    /// The MP4 atom walk, then the trims of each packet symphonia's reader returns.
    pub fn read_mp4(bytes: Vec<u8>) {
        crate::mp4::read_unguarded(bytes);
    }

    /// The RF64/BW64 reader: header, packets and seeks.
    pub fn read_rf64(bytes: Vec<u8>) {
        crate::rf64::read_unguarded(bytes);
    }
}

/// [`open_track`] on any source; `name` prefixes errors.
fn open_source(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    name: &str,
) -> Result<Opened, AudioIoError> {
    guard_decoder(name, || probe_source(source, extension, name))
}

fn probe_source(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    name: &str,
) -> Result<Opened, AudioIoError> {
    let byte_len = source.byte_len().unwrap_or(0);
    let stream = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = extension {
        hint.with_extension(extension);
    }
    let mut format = rf64::probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .in_file(name)?;
    let tags = read_tags(&mut *format);
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| AudioIoError::malformed("no audio track").in_file(name))?;
    let Some(CodecParameters::Audio(params)) = &track.codec_params else {
        return Err(AudioIoError::malformed("no audio track").in_file(name));
    };
    let track_id = track.id;
    let frames = track.num_frames;
    let sample_rate = params
        .sample_rate
        .filter(|rate| SAMPLE_RATES.contains(rate))
        .ok_or_else(|| {
            AudioIoError::unsupported("missing or unsupported sample rate").in_file(name)
        })?;
    // Decoders size their output buffer from the header (frames per packet × channels)
    // before decoding anything; a damaged header asks for gigabytes.
    let channels = params
        .channels
        .as_ref()
        .map_or(0, |channels| channels.count());
    if channels > MAX_CHANNELS {
        return Err(AudioIoError::unsupported(format!("{channels} channels")).in_file(name));
    }
    if let Some(frames) = params.max_frames_per_packet
        && frames.saturating_mul(channels.max(1) as u64) > MAX_PACKET_SAMPLES
    {
        return Err(AudioIoError::malformed(format!("packets of {frames} frames")).in_file(name));
    }
    let codecs = symphonia::default::get_codecs();
    let codec = codecs
        .get_audio_decoder(params.codec)
        .map_or("unknown", |registered| registered.codec.info.short_name);
    // Gapless (the default) trims MP3 and Vorbis to the encoder's delay and padding;
    // `decode` trims the codecs whose decoders leave that to the caller.
    let decoder = codecs
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .in_file(name)?;
    // ALAC's depth is in its magic cookie (byte 5); CAF's description says 0.
    let bits_per_sample = params.bits_per_sample.filter(|bits| *bits > 0).or_else(|| {
        (params.codec == CODEC_ID_ALAC)
            .then(|| {
                params
                    .extra_data
                    .as_ref()?
                    .get(5)
                    .map(|&bits| u32::from(bits))
            })
            .flatten()
    });
    Ok(Opened {
        format,
        decoder,
        track_id,
        sample_rate,
        frames,
        byte_len,
        bits_per_sample,
        codec,
        tags,
    })
}

/// Frames to reserve per channel before decoding a file that declares `declared` frames,
/// so that the buffers are sized once rather than doubled as they fill. The declared
/// length is untrusted: the reserve stays within `max_samples`, and within what a file
/// of `byte_len` bytes holds as PCM (a byte a sample at least). Compressed audio that
/// really is longer grows its buffers as it decodes.
pub(crate) fn reserve_frames(
    declared: Option<u64>,
    byte_len: u64,
    max_samples: usize,
    channels: usize,
) -> usize {
    let most = (max_samples as u64).min(byte_len) / channels.max(1) as u64;
    declared.unwrap_or(0).min(most) as usize
}

/// Every revision's media-level tags (an ID3v2 tag in front of an MP3, then the
/// container's own), up to [`metadata::MAX_MARKERS`].
fn read_tags(format: &mut dyn FormatReader) -> Vec<(String, String)> {
    let mut tags = Vec::new();
    let mut log = format.metadata();
    loop {
        if let Some(revision) = log.current() {
            for tag in &revision.media.tags {
                if tags.len() < metadata::MAX_MARKERS {
                    let value = tag.raw.value.to_string();
                    tags.push((tag_name(tag), value.trim_end_matches('\0').to_string()));
                }
            }
        }
        if log.pop().is_none() {
            return tags;
        }
    }
}

/// A symphonia tag's name as a [`Metadata::info`](crate::Metadata::info) id where one fits
/// (`TrackTitle` → `INAM`), its own key otherwise.
fn tag_name(tag: &Tag) -> String {
    let id = match tag.std {
        Some(StandardTag::TrackTitle(_)) => "INAM",
        Some(StandardTag::Artist(_)) => "IART",
        Some(StandardTag::Album(_)) => "IPRD",
        Some(StandardTag::Comment(_)) => "ICMT",
        Some(StandardTag::Copyright(_)) => "ICOP",
        Some(StandardTag::RecordingDate(_) | StandardTag::ReleaseDate(_)) => "ICRD",
        Some(StandardTag::Genre(_)) => "IGNR",
        Some(StandardTag::Encoder(_)) => "ISFT",
        Some(StandardTag::TrackNumber(_)) => "ITRK",
        Some(StandardTag::Engineer(_)) => "IENG",
        _ => return tag.raw.key.clone(),
    };
    id.to_string()
}

/// The frames of a decoded packet that are audio: `packet.dur` frames after
/// `packet.trim_start`, dropping the encoder's delay and padding and anything decoded
/// past the packet's duration (an AAC decoder returns 1024 frames for a last packet that
/// holds fewer). symphonia 0.6's MP3 and Vorbis decoders apply the trims themselves and
/// return fewer frames than the packet's block, which are then all kept; the others (AAC,
/// ALAC, PCM, FLAC) return the whole block. The first frame kept is at `packet.pts +
/// packet.trim_start` either way.
pub(crate) fn audio_frames(packet: &Packet, decoded_frames: usize) -> Range<usize> {
    let block = packet.block_dur().get();
    if block == 0 || (decoded_frames as u64) < block {
        return 0..decoded_frames;
    }
    let first = packet.trim_start.get().min(block);
    let last = first.saturating_add(packet.dur.get()).min(block);
    first as usize..last as usize
}

/// The timestamp of the first frame [`audio_frames`] keeps, in frames from the start.
pub(crate) fn first_frame(packet: &Packet) -> i64 {
    packet
        .pts
        .get()
        .saturating_add_unsigned(packet.trim_start.get())
}

/// Appends `decoded` to one buffer per channel (`channels.len()` must match its planes).
fn append_planar(
    decoded: &GenericAudioBufferRef<'_>,
    range: Range<usize>,
    channels: &mut [Vec<f32>],
) {
    let start = channels.first().map_or(0, Vec::len);
    let frames = range.len();
    for channel in channels.iter_mut() {
        channel.resize(start + frames, 0.0);
    }
    let mut tails: Vec<&mut [f32]> = channels
        .iter_mut()
        .map(|channel| &mut channel[start..])
        .collect();
    decoded
        .slice(range)
        .copy_to_slice_planar::<f32, _>(&mut tails);
}

/// [`load`] from a file already in memory (an embedded sample, a download). The format
/// comes from the contents; `extension` is a hint. Files that decode to more than
/// [`MAX_SAMPLES`] are refused.
///
/// # Errors
///
/// As [`load`], without I/O errors.
pub fn load_from_memory(
    bytes: Vec<u8>,
    extension: Option<&str>,
) -> Result<AudioFile, AudioIoError> {
    #[cfg(feature = "opus")]
    if opus::is_opus(&bytes) {
        return guard_decoder("memory", || {
            opus::load(Box::new(std::io::Cursor::new(bytes)), MAX_SAMPLES, "memory")
        });
    }
    let opened = open_source(Box::new(std::io::Cursor::new(bytes)), extension, "memory")?;
    decode_all(opened, MAX_SAMPLES, "memory")
}

/// [`load`] with a limit of `max_samples` (frames × channels) instead of [`MAX_SAMPLES`].
///
/// # Errors
///
/// As [`load`], with `max_samples` as the limit.
pub fn load_limited(path: impl AsRef<Path>, max_samples: usize) -> Result<AudioFile, AudioIoError> {
    let path = path.as_ref();
    let name = path.display().to_string();
    #[cfg(feature = "opus")]
    if formats::detect_format(path)? == Some(FileFormat::Opus) {
        let file = File::open(path).in_file(&name)?;
        return guard_decoder(&name, || {
            opus::load(Box::new(std::io::BufReader::new(file)), max_samples, &name)
        });
    }
    decode_all(open_track(path)?, max_samples, &name)
}

/// Decodes every packet of `opened`; `name` prefixes errors.
fn decode_all(opened: Opened, max_samples: usize, name: &str) -> Result<AudioFile, AudioIoError> {
    guard_decoder(name, || decode_packets(opened, max_samples, name))
}

fn decode_packets(
    mut opened: Opened,
    max_samples: usize,
    name: &str,
) -> Result<AudioFile, AudioIoError> {
    let (sample_rate, frames, byte_len) = (opened.sample_rate, opened.frames, opened.byte_len);
    let mut channels: Vec<Vec<f32>> = Vec::new();
    let mut total = 0_usize;
    while let Some(packet) = opened.next_packet(name)? {
        let Some(decoded) = opened.decode(&packet, name)? else {
            continue;
        };
        let spec = decoded.spec();
        let count = spec.channels().count();
        // `append_planar` reads one plane per channel.
        if decoded.num_planes() != count {
            return Err(AudioIoError::unsupported(format!("{count} channels")).in_file(name));
        }
        // The channel count and rate are fixed by the first packet; a stream that changes
        // them mid-file (chained Ogg) is cut there rather than mixed up.
        if channels.is_empty() {
            let reserve = reserve_frames(frames, byte_len, max_samples, count);
            channels = (0..count).map(|_| Vec::with_capacity(reserve)).collect();
        } else if count != channels.len() || spec.rate() != sample_rate {
            break;
        }
        let range = audio_frames(&packet, decoded.frames());
        if total + range.len() * count > max_samples {
            return Err(AudioIoError::too_long(max_samples).in_file(name));
        }
        append_planar(&decoded, range, &mut channels);
        total = channels.len() * channels[0].len();
    }
    if channels.is_empty() {
        return Err(AudioIoError::malformed("no audio").in_file(name));
    }
    Ok(AudioFile {
        channels,
        sample_rate,
    })
}

/// [`load`], then [`AudioFile::resampled`] to `sample_rate`.
///
/// # Errors
///
/// As [`load`], and as [`AudioFile::resampled`]: `sample_rate` outside [`SAMPLE_RATES`],
/// or a result over [`MAX_SAMPLES`].
pub fn load_resampled(path: impl AsRef<Path>, sample_rate: u32) -> Result<AudioFile, AudioIoError> {
    load(path)?.resampled(sample_rate)
}
