//! Which audio file formats Nova reads and writes, found from a file's first bytes or its
//! extension.

use crate::error::{AudioIoError, InFile};
use std::io::Read;
use std::path::Path;

/// A container Nova knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FileFormat {
    /// RIFF WAV.
    Wav,
    /// RF64 or BW64: WAV with 64-bit sizes (past 4 GiB).
    Rf64,
    /// AIFF or AIFF-C.
    Aiff,
    /// FLAC (native FLAC, not in Ogg).
    Flac,
    /// MPEG-1/2 Layer III, with or without an ID3v2 tag.
    Mp3,
    /// Ogg Vorbis.
    OggVorbis,
    /// Ogg Opus (read and written with the `opus` feature).
    Opus,
    /// Core Audio Format: linear PCM or Apple Lossless (ALAC).
    Caf,
    /// MPEG-4 audio (`.m4a`): AAC-LC or Apple Lossless. Read only.
    Mp4,
}

impl FileFormat {
    /// Every format, in the order [`wildcard`] lists them.
    pub const ALL: [FileFormat; 9] = [
        FileFormat::Wav,
        FileFormat::Rf64,
        FileFormat::Aiff,
        FileFormat::Flac,
        FileFormat::Mp3,
        FileFormat::OggVorbis,
        FileFormat::Opus,
        FileFormat::Caf,
        FileFormat::Mp4,
    ];

    /// A display name, such as `"Ogg Vorbis"`.
    pub fn name(self) -> &'static str {
        match self {
            FileFormat::Wav => "WAV",
            FileFormat::Rf64 => "RF64",
            FileFormat::Aiff => "AIFF",
            FileFormat::Flac => "FLAC",
            FileFormat::Mp3 => "MP3",
            FileFormat::OggVorbis => "Ogg Vorbis",
            FileFormat::Opus => "Ogg Opus",
            FileFormat::Caf => "CAF",
            FileFormat::Mp4 => "MPEG-4 audio",
        }
    }

    /// File extensions, lowercase without the dot; the first is the usual one.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            FileFormat::Wav => &["wav", "wave", "bwf"],
            FileFormat::Rf64 => &["rf64", "bw64"],
            FileFormat::Aiff => &["aif", "aiff", "aifc"],
            FileFormat::Flac => &["flac"],
            FileFormat::Mp3 => &["mp3"],
            FileFormat::OggVorbis => &["ogg", "oga"],
            FileFormat::Opus => &["opus"],
            FileFormat::Caf => &["caf", "caff"],
            FileFormat::Mp4 => &["m4a", "mp4", "aac"],
        }
    }

    /// The format an extension (with or without the dot, any case) usually means.
    pub fn from_extension(extension: &str) -> Option<Self> {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|format| format.extensions().contains(&extension.as_str()))
    }

    /// The format of a file from its first bytes (at least 36 are needed for Ogg; 12 for
    /// the rest). `None` for anything else, including Ogg streams that are neither
    /// Vorbis nor Opus.
    pub fn detect(header: &[u8]) -> Option<Self> {
        let at = |range: std::ops::Range<usize>| header.get(range);
        match at(0..4)? {
            b"RIFF" if at(8..12) == Some(b"WAVE") => Some(FileFormat::Wav),
            b"RF64" | b"BW64" if at(8..12) == Some(b"WAVE") => Some(FileFormat::Rf64),
            b"FORM" if matches!(at(8..12), Some(b"AIFF" | b"AIFC")) => Some(FileFormat::Aiff),
            b"fLaC" => Some(FileFormat::Flac),
            b"caff" => Some(FileFormat::Caf),
            b"OggS" if at(28..35) == Some(b"\x01vorbis") => Some(FileFormat::OggVorbis),
            b"OggS" if at(28..36) == Some(b"OpusHead") => Some(FileFormat::Opus),
            _ if at(4..8) == Some(b"ftyp") => Some(FileFormat::Mp4),
            [b'I', b'D', b'3', _] => Some(FileFormat::Mp3),
            // An MPEG audio frame sync: 11 set bits, layer III.
            [0xff, second, ..] if second & 0xe0 == 0xe0 && (second >> 1) & 3 == 1 => {
                Some(FileFormat::Mp3)
            }
            _ => None,
        }
    }

    /// True for the formats this build writes. [`crate::write_wav`] (WAV, and RF64 past
    /// 4 GiB or with [`crate::WavContainer::Rf64`]), [`crate::write_aiff`],
    /// [`crate::write_flac`] and [`crate::write_caf`] are always there. Ogg Vorbis
    /// (`write_ogg_vorbis`) needs the `vorbis-encoder` feature and a native target, Opus
    /// (`write_opus`) the `opus` feature and MP3 (`write_mp3`) the `mp3-encoder` feature.
    /// MPEG-4 audio is never written.
    pub fn can_write(self) -> bool {
        match self {
            FileFormat::Wav
            | FileFormat::Rf64
            | FileFormat::Aiff
            | FileFormat::Flac
            | FileFormat::Caf => true,
            FileFormat::OggVorbis => {
                cfg!(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))
            }
            FileFormat::Opus => cfg!(feature = "opus"),
            FileFormat::Mp3 => cfg!(feature = "mp3-encoder"),
            FileFormat::Mp4 => false,
        }
    }
}

/// The format of the file at `path`, from its contents (not its extension); `None` when
/// it isn't one Nova reads.
///
/// # Errors
///
/// The file couldn't be opened or read.
pub fn detect_format(path: impl AsRef<Path>) -> Result<Option<FileFormat>, AudioIoError> {
    let path = path.as_ref();
    let mut header = Vec::with_capacity(64);
    std::fs::File::open(path)
        .and_then(|file| file.take(64).read_to_end(&mut header))
        .in_file(path.display())?;
    Ok(FileFormat::detect(&header))
}

/// Every extension this build reads, for file choosers (`.opus` only with the `opus`
/// feature).
pub fn readable_extensions() -> Vec<&'static str> {
    FileFormat::ALL
        .iter()
        .filter(|format| cfg!(feature = "opus") || **format != FileFormat::Opus)
        .flat_map(|format| format.extensions().iter().copied())
        .collect()
}

/// `*.wav;*.wave;…`: every readable extension as a file-chooser pattern.
pub fn wildcard() -> String {
    readable_extensions()
        .iter()
        .map(|extension| format!("*.{extension}"))
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_found_by_contents_and_extension() {
        assert_eq!(
            FileFormat::detect(b"RIFF\0\0\0\0WAVE"),
            Some(FileFormat::Wav)
        );
        assert_eq!(
            FileFormat::detect(b"BW64\0\0\0\0WAVE"),
            Some(FileFormat::Rf64)
        );
        assert_eq!(
            FileFormat::detect(b"FORM\0\0\0\0AIFC"),
            Some(FileFormat::Aiff)
        );
        assert_eq!(FileFormat::detect(b"caff\0\x01\0\0"), Some(FileFormat::Caf));
        assert_eq!(
            FileFormat::detect(b"\0\0\0\x20ftypM4A "),
            Some(FileFormat::Mp4)
        );
        assert_eq!(FileFormat::detect(b"ID3\x04"), Some(FileFormat::Mp3));
        assert_eq!(
            FileFormat::detect(&[0xff, 0xfb, 0x90, 0]),
            Some(FileFormat::Mp3)
        );
        let mut opus = b"OggS".to_vec();
        opus.resize(28, 0);
        opus.extend_from_slice(b"OpusHead");
        assert_eq!(FileFormat::detect(&opus), Some(FileFormat::Opus));
        opus[30] = b'X';
        assert_eq!(FileFormat::detect(&opus), None);
        assert_eq!(FileFormat::detect(b"RIFF\0\0\0\0AVI "), None);
        assert_eq!(FileFormat::detect(b""), None);
        assert_eq!(FileFormat::from_extension(".AIF"), Some(FileFormat::Aiff));
        assert_eq!(FileFormat::from_extension("m4a"), Some(FileFormat::Mp4));
        assert_eq!(FileFormat::from_extension("txt"), None);
        assert!(wildcard().starts_with("*.wav;*.wave;"));
        assert!(readable_extensions().contains(&"caf"));
        assert!(FileFormat::Caf.can_write() && !FileFormat::Mp4.can_write());
    }
}
