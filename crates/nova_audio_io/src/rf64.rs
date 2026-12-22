//! Reading RF64 and BW64 (EBU Tech 3306, ITU-R BS.2088): WAV files past 4 GiB, whose
//! 64-bit sizes live in a `ds64` chunk. Symphonia's WAV reader only knows RIFF, so this is
//! a symphonia `FormatReader` for linear PCM (8/16/24/32-bit integer, 32/64-bit float,
//! plain or extensible) that feeds symphonia's PCM decoder; [`probe`] registers it beside
//! symphonia's own formats.

use std::io::{Seek, SeekFrom};
use std::sync::OnceLock;

use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F64LE, CODEC_ID_PCM_S16LE, CODEC_ID_PCM_S24LE,
    CODEC_ID_PCM_S32LE, CODEC_ID_PCM_U8,
};
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters};
use symphonia::core::common::{FourCc, Tier};
use symphonia::core::errors::{
    Error, Result, SeekErrorKind, decode_error, seek_error, unsupported_error,
};
use symphonia::core::formats::probe::{
    Probe, ProbeDataMatchSpec, ProbeFormatData, ProbeableFormat, Score, Scoreable,
};
use symphonia::core::formats::{
    FormatId, FormatInfo, FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
};
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, ScopedStream};
use symphonia::core::meta::{Metadata, MetadataLog};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};

/// Frames per packet handed to the decoder.
const PACKET_FRAMES: u64 = 4096;

pub(crate) const RF64_FORMAT_INFO: FormatInfo = FormatInfo {
    format: FormatId::new(FourCc::new(*b"RF64")),
    short_name: "rf64",
    long_name: "RF64 / BW64 (WAV with 64-bit sizes)",
};

/// Symphonia's probe with every enabled format plus RF64/BW64, and MP4 through
/// [`crate::mp4::Mp4Reader`].
pub(crate) fn probe() -> &'static Probe {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    PROBE.get_or_init(|| {
        let mut probe = Probe::default();
        // The preferred tier is tried first, so it answers "ftyp" ahead of symphonia's
        // own isomp4 reader.
        probe.register_format_at_tier::<crate::mp4::Mp4Reader<'_>>(Tier::Preferred);
        symphonia::default::register_enabled_formats(&mut probe);
        probe.register_format::<Rf64Reader<'_>>();
        probe
    })
}

pub(crate) struct Rf64Reader<'s> {
    reader: MediaSourceStream<'s>,
    tracks: Vec<Track>,
    media_info: MediaInfo,
    metadata: MetadataLog,
    /// Bytes per frame.
    block: u64,
    data_start: u64,
    data_end: u64,
}

impl Scoreable for Rf64Reader<'_> {
    fn score(mut source: ScopedStream<&mut MediaSourceStream<'_>>) -> Result<Score> {
        let marker = source.read_quad_bytes()?;
        let _riff_size = source.read_u32()?;
        if (&marker == b"RF64" || &marker == b"BW64") && &source.read_quad_bytes()? == b"WAVE" {
            Ok(Score::Supported(255))
        } else {
            Ok(Score::Unsupported)
        }
    }
}

impl ProbeableFormat<'_> for Rf64Reader<'_> {
    fn try_probe_new(
        source: MediaSourceStream<'_>,
        options: FormatOptions,
    ) -> Result<Box<dyn FormatReader + '_>> {
        Ok(Box::new(Rf64Reader::try_new(source, options)?))
    }

    fn probe_data() -> &'static [ProbeFormatData] {
        &[ProbeFormatData {
            spec: ProbeDataMatchSpec {
                extensions: &["wav", "rf64", "bw64"],
                mime_types: &["audio/x-rf64"],
                markers: &[b"RF64", b"BW64"],
            },
            info: RF64_FORMAT_INFO,
        }]
    }
}

/// The parts of `fmt ` the reader needs.
struct Format {
    codec: AudioCodecId,
    channels: Channels,
    sample_rate: u32,
    block: u64,
    bits: u32,
    valid_bits: u32,
}

fn parse_format(fmt: &[u8]) -> Result<Format> {
    if fmt.len() < 16 {
        return decode_error("rf64: fmt chunk too short");
    }
    let u16_at = |at: usize| u16::from_le_bytes([fmt[at], fmt[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes([fmt[at], fmt[at + 1], fmt[at + 2], fmt[at + 3]]);
    let mut tag = u16_at(0);
    let count = u16_at(2);
    let sample_rate = u32_at(4);
    let block = u64::from(u16_at(12));
    let bits = u32::from(u16_at(14));
    let mut valid_bits = bits;
    let mut mask = None;
    if tag == 0xfffe {
        if fmt.len() < 40 {
            return decode_error("rf64: extensible fmt chunk too short");
        }
        valid_bits = u32::from(u16_at(18)).clamp(1, bits.max(1));
        mask = Some(u32_at(20));
        tag = u16_at(24);
    }
    let codec = match (tag, bits) {
        (1, 8) => CODEC_ID_PCM_U8,
        (1, 16) => CODEC_ID_PCM_S16LE,
        (1, 24) => CODEC_ID_PCM_S24LE,
        (1, 32) => CODEC_ID_PCM_S32LE,
        (3, 32) => CODEC_ID_PCM_F32LE,
        (3, 64) => CODEC_ID_PCM_F64LE,
        _ => return unsupported_error("rf64: only linear PCM and float are supported"),
    };
    if count == 0 || usize::from(count) > crate::MAX_CHANNELS {
        return unsupported_error("rf64: unsupported channel count");
    }
    if block != u64::from(u32::from(count) * bits / 8) {
        return decode_error("rf64: block align doesn't match the format");
    }
    // The file's speaker mask when it names one position per channel, else unnamed
    // channels in order.
    let channels = mask
        .and_then(Position::from_wave_channel_mask)
        .filter(|positions| positions.bits().count_ones() == u32::from(count))
        .map_or(Channels::Discrete(count), Channels::Positioned);
    Ok(Format {
        codec,
        channels,
        sample_rate,
        block,
        bits,
        valid_bits,
    })
}

impl<'s> Rf64Reader<'s> {
    fn try_new(mut source: MediaSourceStream<'s>, _options: FormatOptions) -> Result<Self> {
        let marker = source.read_quad_bytes()?;
        if &marker != b"RF64" && &marker != b"BW64" {
            return unsupported_error("rf64: not an RF64 or BW64 file");
        }
        let _riff_size = source.read_u32()?;
        if &source.read_quad_bytes()? != b"WAVE" {
            return unsupported_error("rf64: not a WAVE file");
        }
        // ds64 comes first: RIFF size, data size, sample count (then a table, unused).
        let id = source.read_quad_bytes()?;
        let size = source.read_u32()?;
        if &id != b"ds64" || size < 24 {
            return decode_error("rf64: missing ds64 chunk");
        }
        let _riff64 = source.read_u64()?;
        let data64 = source.read_u64()?;
        let _frames64 = source.read_u64()?;
        source.ignore_bytes(u64::from(size - 24) + u64::from(size & 1))?;

        let mut format = None;
        loop {
            let id = source.read_quad_bytes()?;
            let size32 = source.read_u32()?;
            match &id {
                b"fmt " => {
                    if size32 > 1024 {
                        return decode_error("rf64: fmt chunk too long");
                    }
                    let body = source.read_boxed_slice_exact(size32 as usize)?;
                    source.ignore_bytes(u64::from(size32 & 1))?;
                    format = Some(parse_format(&body)?);
                }
                b"data" => {
                    let Some(format) = format else {
                        return decode_error("rf64: data before fmt");
                    };
                    let size = if size32 == u32::MAX {
                        data64
                    } else {
                        u64::from(size32)
                    };
                    let data_start = source.pos();
                    // A recording cut short says more than the file holds.
                    let size = source
                        .byte_len()
                        .map_or(size, |len| size.min(len.saturating_sub(data_start)));
                    let frames = size / format.block;
                    let mut params = AudioCodecParameters::new();
                    params
                        .for_codec(format.codec)
                        .with_sample_rate(format.sample_rate)
                        .with_bits_per_coded_sample(format.bits)
                        .with_bits_per_sample(format.valid_bits)
                        .with_channels(format.channels)
                        .with_max_frames_per_packet(PACKET_FRAMES);
                    let mut track = Track::new(0);
                    track
                        .with_codec_params(CodecParameters::Audio(params))
                        .with_num_frames(frames)
                        .with_duration(Duration::new(frames));
                    let media_info = MediaInfo::from_track(&track);
                    return Ok(Self {
                        reader: source,
                        tracks: vec![track],
                        media_info,
                        metadata: MetadataLog::default(),
                        block: format.block,
                        data_start,
                        // With no known length (an unseekable source) `ds64` alone sets the size.
                        data_end: data_start.saturating_add(frames * format.block),
                    });
                }
                _ => source.ignore_bytes(u64::from(size32) + u64::from(size32 & 1))?,
            }
        }
    }
}

impl FormatReader for Rf64Reader<'_> {
    fn format_info(&self) -> &FormatInfo {
        &RF64_FORMAT_INFO
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let position = self.reader.pos();
        let frames = (self.data_end.saturating_sub(position) / self.block).min(PACKET_FRAMES);
        if frames == 0 {
            return Ok(None);
        }
        let bytes = self
            .reader
            .read_boxed_slice_exact((frames * self.block) as usize)?;
        let Ok(pts) = i64::try_from((position - self.data_start) / self.block) else {
            return Ok(None);
        };
        Ok(Some(Packet::new(
            0,
            Timestamp::new(pts),
            Duration::new(frames),
            bytes,
        )))
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.metadata.metadata()
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn seek(&mut self, _mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        let track = &self.tracks[0];
        let required_ts = match to {
            SeekTo::Timestamp { ts, .. } => ts,
            SeekTo::Time { time, .. } => track
                .time_base
                .and_then(|base| base.calc_timestamp(time))
                .ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?,
        };
        let Ok(frame) = u64::try_from(required_ts.get()) else {
            return seek_error(SeekErrorKind::OutOfRange);
        };
        if track.num_frames.is_some_and(|frames| frame > frames) {
            return seek_error(SeekErrorKind::OutOfRange);
        }
        if !self.reader.is_seekable() {
            return seek_error(SeekErrorKind::Unseekable);
        }
        self.reader
            .seek(SeekFrom::Start(self.data_start + frame * self.block))?;
        Ok(SeekedTo {
            track_id: 0,
            actual_ts: required_ts,
            required_ts,
        })
    }

    fn into_inner<'a>(self: Box<Self>) -> MediaSourceStream<'a>
    where
        Self: 'a,
    {
        self.reader
    }
}

/// Reads `bytes` as RF64 with no panic guard: the header, every packet, and seeks to the
/// start, the middle and the end. See [`crate::unguarded`].
pub(crate) fn read_unguarded(bytes: Vec<u8>) {
    /// Packets read after each seek.
    const MAX_PACKETS: usize = 64;
    let source = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let Ok(mut reader) = Rf64Reader::try_new(source, FormatOptions::default()) else {
        return;
    };
    let frames = reader.tracks[0].num_frames.unwrap_or(0);
    for frame in [frames, frames / 2, 0, frames.saturating_add(1)] {
        let seek = SeekTo::Timestamp {
            ts: Timestamp::new(i64::try_from(frame).unwrap_or(i64::MAX)),
            track_id: 0,
        };
        if reader.seek(SeekMode::Accurate, seek).is_err() {
            continue;
        }
        for _ in 0..MAX_PACKETS {
            let Ok(Some(packet)) = reader.next_packet() else {
                break;
            };
            assert!(packet.dur.get() <= PACKET_FRAMES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rf64_cannot_hold_are_refused() {
        let mut fmt = vec![0u8; 16];
        fmt[0] = 2; // ADPCM
        fmt[2] = 1;
        assert!(parse_format(&fmt).is_err());
        assert!(parse_format(&fmt[..10]).is_err());
        // 16-bit stereo with a block align that doesn't match.
        let mut fmt = vec![1, 0, 2, 0, 0x44, 0xac, 0, 0, 0, 0, 0, 0, 3, 0, 16, 0];
        assert!(parse_format(&fmt).is_err());
        fmt[12] = 4;
        assert!(parse_format(&fmt).is_ok());
    }

    #[test]
    fn wide_channel_counts_without_a_speaker_mask_read_as_unnamed_channels() {
        // 8-bit PCM with 33 and 64 channels (block align = channels): more channels than
        // a 32-bit speaker mask has positions.
        for count in [33u8, 64] {
            let fmt = vec![1, 0, count, 0, 0x44, 0xac, 0, 0, 0, 0, 0, 0, count, 0, 8, 0];
            let format = parse_format(&fmt).unwrap();
            assert_eq!(format.channels, Channels::Discrete(u16::from(count)));
        }
    }
}
