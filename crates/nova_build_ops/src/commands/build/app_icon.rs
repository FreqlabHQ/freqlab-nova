//! The standalone app's icon (plugin.toml `icon`): a square PNG next to plugin.toml, at
//! least 256 pixels a side (1024 is best), scaled down to each size a system shows.
//!
//! - macOS: `Contents/Resources/AppIcon.icns`, which the `Info.plist`'s `CFBundleIconFile`
//!   names, laid out as `iconutil` writes one.
//! - Windows: icon images in the program's resources ([`super::windows_resource`]).
//! - Linux: the PNG beside the program, which `nova bundle`'s desktop entry names.
//!
//! Scaling averages the pixels each new one covers, weighted by how much of each it
//! covers, with colours weighted by their alpha so transparent edges don't darken.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::metadata::PluginProductMetadata;
use crate::process::run;

/// The smallest icon plugin.toml may give: Windows shows icons up to 256 pixels.
const MIN_SIZE: u32 = 256;

/// The base name of the icon file in a macOS app's `Contents/Resources`.
const MAC_ICON: &str = "AppIcon";

/// A square picture, 8-bit RGBA, rows top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Picture {
    size: u32,
    rgba: Vec<u8>,
}

impl Picture {
    /// `plugin`'s icon, if plugin.toml gives one.
    pub(crate) fn of(ctx: &BuildContext, plugin: &PluginProductMetadata) -> Result<Option<Self>> {
        icon_path(ctx, plugin)?
            .map(|path| {
                let bytes = std::fs::read(&path)
                    .map_err(|error| format!("icon {}: {error}", path.display()))?;
                Self::decode(&bytes)
                    .map_err(|problem| format!("icon {}: {problem}", path.display()).into())
            })
            .transpose()
    }

    fn decode(bytes: &[u8]) -> std::result::Result<Self, String> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
        let size = reader
            .output_buffer_size()
            .ok_or("the picture is too large")?;
        let mut buffer = vec![0; size];
        let frame = reader
            .next_frame(&mut buffer)
            .map_err(|error| error.to_string())?;
        let (width, height) = (frame.width, frame.height);
        if width != height {
            return Err(format!("it must be square, not {width}x{height}"));
        }
        if width < MIN_SIZE {
            return Err(format!(
                "it must be at least {MIN_SIZE}x{MIN_SIZE} (1024x1024 is best), not {width}x{height}"
            ));
        }
        let pixels = &buffer[..frame.buffer_size()];
        let rgba = match frame.color_type {
            png::ColorType::Rgba => pixels.to_vec(),
            png::ColorType::Rgb => pixels
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[r, g, b]| [r, g, b, 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => pixels
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|&[v, a]| [v, v, v, a])
                .collect(),
            png::ColorType::Grayscale => pixels.iter().flat_map(|&v| [v, v, v, 255]).collect(),
            png::ColorType::Indexed => return Err("its palette couldn't be expanded".into()),
        };
        Ok(Self { size: width, rgba })
    }

    /// The width and height.
    pub(crate) fn size(&self) -> u32 {
        self.size
    }

    /// The picture at `size` pixels a side, which is at most its own.
    pub(crate) fn scaled(&self, size: u32) -> Self {
        if size >= self.size {
            return self.clone();
        }
        let from = self.size as usize;
        let to = size as usize;
        // Colours weighted by alpha, as floats.
        let premultiplied: Vec<f32> = self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| {
                let alpha = f32::from(a) / 255.0;
                [
                    f32::from(r) * alpha,
                    f32::from(g) * alpha,
                    f32::from(b) * alpha,
                    f32::from(a),
                ]
            })
            .collect();
        let weights = box_weights(from, to);
        // Across each row, then down each column.
        let mut across = vec![0.0f32; from * to * 4];
        for row in 0..from {
            for (column, taps) in weights.iter().enumerate() {
                for &(source, weight) in taps {
                    for channel in 0..4 {
                        across[(row * to + column) * 4 + channel] +=
                            premultiplied[(row * from + source) * 4 + channel] * weight;
                    }
                }
            }
        }
        let mut down = vec![0.0f32; to * to * 4];
        for (row, taps) in weights.iter().enumerate() {
            for &(source, weight) in taps {
                for column in 0..to {
                    for channel in 0..4 {
                        down[(row * to + column) * 4 + channel] +=
                            across[(source * to + column) * 4 + channel] * weight;
                    }
                }
            }
        }
        let rgba = down
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let alpha = p[3] / 255.0;
                let colour = |value: f32| {
                    if alpha > 0.0 {
                        to_byte(value / alpha)
                    } else {
                        0
                    }
                };
                [colour(p[0]), colour(p[1]), colour(p[2]), to_byte(p[3])]
            })
            .collect();
        Self { size, rgba }
    }

    /// The picture as a PNG file.
    pub(crate) fn png(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, self.size, self.size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("writing an icon: {error}"))?;
        writer
            .write_image_data(&self.rgba)
            .map_err(|error| format!("writing an icon: {error}"))?;
        writer
            .finish()
            .map_err(|error| format!("writing an icon: {error}"))?;
        Ok(bytes)
    }

    /// `ic04`/`ic05` data: `ARGB`, then the alpha, red, green and blue planes, each
    /// run-length coded (here as literal runs only: a count byte of n - 1, then n bytes).
    fn argb(&self) -> Vec<u8> {
        let mut out = b"ARGB".to_vec();
        for channel in [3, 0, 1, 2] {
            let plane: Vec<u8> = self
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[channel])
                .collect();
            for run in plane.chunks(128) {
                out.push((run.len() - 1) as u8);
                out.extend_from_slice(run);
            }
        }
        out
    }
}

/// For each of `to` pixels, the `from` pixels it covers and the share of it each covers.
fn box_weights(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f64 / to as f64;
    (0..to)
        .map(|index| {
            let start = index as f64 * scale;
            let end = start + scale;
            (start.floor() as usize..(end.ceil() as usize).min(from))
                .filter_map(|source| {
                    let covered = end.min(source as f64 + 1.0) - start.max(source as f64);
                    (covered > 0.0).then_some((source, (covered / scale) as f32))
                })
                .collect()
        })
        .collect()
}

fn to_byte(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

/// The icon file plugin.toml gives `plugin`, next to plugin.toml.
pub(crate) fn icon_path(
    ctx: &BuildContext,
    plugin: &PluginProductMetadata,
) -> Result<Option<PathBuf>> {
    let Some(file) = &plugin.icon else {
        return Ok(None);
    };
    let dir = ctx
        .manifest_path
        .parent()
        .ok_or("plugin.toml has no folder")?;
    let path = dir.join(file);
    crate::paths::ensure_exists(&path, "icon")?;
    Ok(Some(path))
}

/// The `.icns` of `picture`, with the entries `iconutil` writes for its size: PNG data but
/// for 16 and 32 pixels (`ic04`, `ic05`), which are ARGB.
pub(crate) fn icns(picture: &Picture) -> Result<Vec<u8>> {
    const ENTRIES: [(&[u8; 4], u32); 10] = [
        (b"ic04", 16),
        (b"ic05", 32),
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic07", 128),
        (b"ic13", 256),
        (b"ic08", 256),
        (b"ic14", 512),
        (b"ic09", 512),
        (b"ic10", 1024),
    ];
    let mut body = Vec::new();
    for (kind, size) in ENTRIES {
        if size > picture.size() {
            continue;
        }
        let scaled = picture.scaled(size);
        let data = if size <= 32 && kind.starts_with(b"ic0") {
            scaled.argb()
        } else {
            scaled.png()?
        };
        body.extend_from_slice(kind);
        body.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
        body.extend_from_slice(&data);
    }
    let mut file = b"icns".to_vec();
    file.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    file.extend_from_slice(&body);
    Ok(file)
}

/// Gives the macOS app at `app` `plugin`'s icon: `Contents/Resources/AppIcon.icns`, named
/// by the `Info.plist`. Before signing.
pub(crate) fn add_to_mac_app(
    ctx: &BuildContext,
    plugin: &PluginProductMetadata,
    app: &Path,
) -> Result<()> {
    let Some(picture) = Picture::of(ctx, plugin)? else {
        return Ok(());
    };
    let resources = app.join("Contents/Resources");
    std::fs::create_dir_all(&resources)?;
    std::fs::write(resources.join(format!("{MAC_ICON}.icns")), icns(&picture)?)?;
    run(Command::new("plutil")
        .args(["-replace", "CFBundleIconFile", "-string", MAC_ICON])
        .arg(app.join("Contents/Info.plist")))?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A `size` square, opaque red on the left half and transparent on the right.
    pub(crate) fn half_red(size: u32) -> Picture {
        let rgba = (0..size * size)
            .flat_map(|index| {
                if index % size < size / 2 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 0]
                }
            })
            .collect();
        Picture { size, rgba }
    }

    #[test]
    fn scaling_averages_what_each_pixel_covers_without_darkening_the_edge() {
        let picture = half_red(512);
        let small = picture.scaled(3);
        assert_eq!(small.size(), 3);
        // The middle column covers half red, half transparent: red at half alpha, not a
        // dark or blue mix.
        let middle = &small.rgba[4..8];
        assert_eq!(middle, &[255, 0, 0, 128]);
        assert_eq!(&small.rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(small.rgba[11], 0);
        assert_eq!(picture.scaled(512), picture);
    }

    #[test]
    fn a_picture_round_trips_through_png_and_must_be_square_and_large_enough() {
        let picture = half_red(256);
        let bytes = picture.png().unwrap();
        assert_eq!(Picture::decode(&bytes).unwrap(), picture);

        let small = half_red(128).png().unwrap();
        assert!(
            Picture::decode(&small)
                .unwrap_err()
                .contains("at least 256x256")
        );
        let mut wide = Vec::new();
        let mut encoder = png::Encoder::new(&mut wide, 300, 256);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![0; 300 * 256 * 3])
            .unwrap();
        assert!(Picture::decode(&wide).unwrap_err().contains("square"));
        assert!(Picture::decode(b"not a png").is_err());
    }

    #[test]
    fn the_icns_has_iconutils_entries_up_to_the_pictures_size() {
        let file = icns(&half_red(512)).unwrap();
        assert_eq!(&file[..4], b"icns");
        assert_eq!(
            u32::from_be_bytes(file[4..8].try_into().unwrap()) as usize,
            file.len()
        );
        let mut kinds = Vec::new();
        let mut at = 8;
        while at < file.len() {
            let length = u32::from_be_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            let data = &file[at + 8..at + length];
            let kind = std::str::from_utf8(&file[at..at + 4]).unwrap().to_string();
            let magic: &[u8] = if kind == "ic04" || kind == "ic05" {
                b"ARGB"
            } else {
                b"\x89PNG"
            };
            assert!(data.starts_with(magic), "{kind}");
            kinds.push(kind);
            at += length;
        }
        assert_eq!(
            kinds,
            [
                "ic04", "ic05", "ic11", "ic12", "ic07", "ic13", "ic08", "ic14", "ic09"
            ]
        );
        // 16 pixels: four planes of 256 bytes, each two literal runs of 128.
        let argb = half_red(256).scaled(16).argb();
        assert_eq!(argb.len(), 4 + 4 * (256 + 2));
        assert_eq!(argb[4], 127);
    }
}
