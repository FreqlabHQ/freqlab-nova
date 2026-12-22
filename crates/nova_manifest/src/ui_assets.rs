//! Checks on an editor's images and media before they are bundled into the plugin.
//!
//! The editor's files are embedded in the plugin binary and served from memory, so a large
//! asset costs binary size and load time in every host, and an image past the GPU's
//! texture limit may not draw at all. Filmstrips are where this bites: 128 frames of a
//! 256 px knob is a 32768 px tall PNG.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// A single asset larger than this is reported.
pub const LARGE_ASSET_BYTES: u64 = 2 * 1024 * 1024;
/// An editor whose assets add up to more than this is reported.
pub const LARGE_BUNDLE_BYTES: u64 = 48 * 1024 * 1024;
/// The largest image side every WebKit and WebView2 GPU path draws (a common maximum
/// texture size); longer images may draw blank or be refused.
pub const MAX_IMAGE_SIDE: u32 = 16384;

/// Extensions of files that are already compressed: zipping them again only costs time.
pub const COMPRESSED_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "avif", "gif", "woff", "woff2", "mp3", "ogg", "m4a", "mp4",
    "webm", "zip", "gz", "br",
];

/// Whether `path`'s extension marks an already-compressed file.
pub fn is_compressed(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            COMPRESSED_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// Something worth fixing about an editor's assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetWarning {
    /// The file, relative to the directory checked (empty for the whole directory).
    pub path: String,
    /// What is wrong (the size found) and what to do about it, as one sentence for the build
    /// log.
    pub message: String,
}

impl std::fmt::Display for AssetWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Checks every file under `dir` (recursively; `node_modules` skipped): single files over
/// [`LARGE_ASSET_BYTES`], PNGs with a side over [`MAX_IMAGE_SIDE`], and a total over
/// [`LARGE_BUNDLE_BYTES`]. A missing directory has nothing to report.
///
/// # Errors
///
/// An I/O error when a directory under `dir` can't be listed, or a file's type, size or PNG
/// header can't be read. Oversized assets are warnings in the `Ok` value, never errors.
pub fn check_ui_assets(dir: &Path) -> io::Result<Vec<AssetWarning>> {
    let mut warnings = Vec::new();
    let mut total = 0;
    if dir.is_dir() {
        walk(dir, dir, &mut warnings, &mut total)?;
    }
    if total > LARGE_BUNDLE_BYTES {
        warnings.push(AssetWarning {
            path: String::new(),
            message: format!(
                "the editor's files add up to {}, all embedded in the plugin; compress images (WebP, fewer filmstrip frames) or load large media from disk",
                mebibytes(total)
            ),
        });
    }
    Ok(warnings)
}

fn walk(
    root: &Path,
    dir: &Path,
    warnings: &mut Vec<AssetWarning>,
    total: &mut u64,
) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if entry.file_name() != "node_modules" {
                walk(root, &path, warnings, total)?;
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let size = entry.metadata()?.len();
        *total += size;
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if size > LARGE_ASSET_BYTES {
            warnings.push(AssetWarning {
                path: relative.clone(),
                message: format!(
                    "{} is embedded in the plugin and loaded with the editor; compress it or split it",
                    mebibytes(size)
                ),
            });
        }
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
            && let Some((width, height)) = png_size(&path)?
            && width.max(height) > MAX_IMAGE_SIDE
        {
            warnings.push(AssetWarning {
                path: relative,
                message: format!(
                    "{width} x {height} px is past the {MAX_IMAGE_SIDE} px some GPUs draw; use fewer or smaller filmstrip frames, or split the strip"
                ),
            });
        }
    }
    Ok(())
}

/// A PNG's width and height from its header, or `None` if the file isn't a PNG.
///
/// # Errors
///
/// An I/O error when the file can't be opened or read. A file that is too short or isn't a PNG
/// is `Ok(None)`.
pub fn png_size(path: &Path) -> io::Result<Option<(u32, u32)>> {
    let mut header = [0u8; 24];
    let mut file = fs::File::open(path)?;
    if file.read(&mut header)? < header.len()
        || header[..8] != *b"\x89PNG\r\n\x1a\n"
        || header[12..16] != *b"IHDR"
    {
        return Ok(None);
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    Ok(Some((width, height)))
}

fn mebibytes(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nova-ui-assets-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend([8, 6, 0, 0, 0]);
        bytes
    }

    #[test]
    fn reads_a_png_size_from_its_header() {
        let dir = temp_dir("size");
        fs::write(dir.join("strip.png"), png_header(128, 8320)).unwrap();
        fs::write(dir.join("fake.png"), b"not a png at all, just text").unwrap();
        assert_eq!(png_size(&dir.join("strip.png")).unwrap(), Some((128, 8320)));
        assert_eq!(png_size(&dir.join("fake.png")).unwrap(), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reports_tall_filmstrips_and_large_files_but_not_small_ones() {
        let dir = temp_dir("check");
        fs::create_dir_all(dir.join("skin")).unwrap();
        fs::write(dir.join("skin/knob.png"), png_header(128, 8320)).unwrap();
        fs::write(dir.join("skin/strip@2x.png"), png_header(256, 32768)).unwrap();
        fs::write(
            dir.join("intro.mp4"),
            vec![0u8; LARGE_ASSET_BYTES as usize + 1],
        )
        .unwrap();
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        fs::write(
            dir.join("node_modules/huge.bin"),
            vec![0u8; LARGE_ASSET_BYTES as usize + 1],
        )
        .unwrap();
        let warnings = check_ui_assets(&dir).unwrap();
        let paths: Vec<_> = warnings
            .iter()
            .map(|warning| warning.path.as_str())
            .collect();
        assert_eq!(paths, ["intro.mp4", "skin/strip@2x.png"]);
        assert!(warnings[1].to_string().contains("256 x 32768 px"));
        assert!(check_ui_assets(&dir.join("missing")).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn already_compressed_files_are_recognised_by_extension() {
        assert!(is_compressed(Path::new("assets/knob@2x.PNG")));
        assert!(is_compressed(Path::new("fonts/a.woff2")));
        assert!(!is_compressed(Path::new("index.html")));
        assert!(!is_compressed(Path::new("background.svg")));
    }
}
