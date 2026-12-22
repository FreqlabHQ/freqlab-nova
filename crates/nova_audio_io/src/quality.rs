//! How hard the lossy writers compress, as a value rather than an index into a list.

use crate::FileFormat;

/// The quality a lossy writer (`write_ogg_vorbis`, `write_opus`, `write_mp3`: each behind
/// its feature) aims for.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Quality {
    /// Variable bitrate at a quality from 0.0 (smallest file) to 1.0 (best sound):
    /// Vorbis quality −0.2..1.0, Opus 16..128 kbps per channel, MP3 LAME-style V9..V0.
    Vbr(f32),
    /// A bitrate in kbps: average for Vorbis (ABR) and Opus (constrained VBR), constant
    /// for MP3 (snapped to the nearest MP3 bitrate).
    Bitrate(u32),
}

impl Default for Quality {
    /// `Vbr(0.6)`: Vorbis q5 (about 160 kbps stereo), Opus 2 × 83 kbps, MP3 V3.6.
    fn default() -> Self {
        Quality::Vbr(0.6)
    }
}

impl Quality {
    /// The VBR quality clamped to 0..=1 (NaN as the default's).
    #[cfg_attr(
        not(any(feature = "opus", feature = "vorbis-encoder", feature = "mp3-encoder")),
        expect(dead_code, reason = "only the lossy encoders take a VBR quality")
    )]
    pub(crate) fn vbr_amount(quality: f32) -> f32 {
        if quality.is_nan() {
            0.6
        } else {
            quality.clamp(0.0, 1.0)
        }
    }
}

impl FileFormat {
    /// The quality choices to offer for this format, as `(label, quality)`; empty for
    /// lossless formats, and for lossy ones this build can't write.
    pub fn quality_options(self) -> Vec<(String, Quality)> {
        if !self.can_write() {
            return Vec::new();
        }
        match self {
            FileFormat::OggVorbis => {
                let mut options: Vec<(String, Quality)> = (0..=10)
                    .map(|q| (format!("VBR q{q}"), Quality::Vbr(0.1 * q as f32)))
                    .collect();
                options.extend(
                    [64, 96, 128, 160, 192, 256, 320]
                        .map(|kbps| (format!("{kbps} kbps ABR"), Quality::Bitrate(kbps))),
                );
                options
            }
            FileFormat::Opus => [32, 48, 64, 96, 128, 160, 192, 256]
                .map(|kbps| (format!("{kbps} kbps"), Quality::Bitrate(kbps)))
                .into_iter()
                .chain((1..=10).map(|q| (format!("VBR {q}/10"), Quality::Vbr(0.1 * q as f32))))
                .collect(),
            FileFormat::Mp3 => (0..=9)
                .map(|v| (format!("VBR V{v}"), Quality::Vbr(1.0 - v as f32 / 9.0)))
                .chain(
                    [96, 128, 160, 192, 224, 256, 320]
                        .map(|kbps| (format!("CBR {kbps} kbps"), Quality::Bitrate(kbps))),
                )
                .collect(),
            _ => Vec::new(),
        }
    }
}
