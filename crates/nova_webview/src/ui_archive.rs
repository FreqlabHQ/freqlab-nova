//! Reader for the editor bundle archive that `nova_build` embeds in release builds.
//!
//! The archive is a plain zip written by Nova's own build: one central directory, no zip64,
//! no encryption, every entry stored or deflated (media that is already compressed is stored,
//! text is deflated). This reader accepts exactly that and nothing more, so a plugin carries
//! a few hundred lines instead of a general zip library. Stored entries come back as slices
//! of the embedded bytes, without a copy.
//!
//! The bytes come from the plugin binary itself, but the reader still treats them as
//! untrusted: every offset and size is bounds-checked, inflation is capped at the declared
//! size, and each entry's CRC-32 is verified.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

const END_OF_CENTRAL_DIRECTORY: u32 = 0x0605_4b50;
const CENTRAL_DIRECTORY_ENTRY: u32 = 0x0201_4b50;
const LOCAL_FILE_HEADER: u32 = 0x0403_4b50;
const END_OF_CENTRAL_DIRECTORY_LEN: usize = 22;
const CENTRAL_DIRECTORY_ENTRY_LEN: usize = 46;
const LOCAL_FILE_HEADER_LEN: usize = 30;
const MAX_COMMENT_LEN: usize = u16::MAX as usize;
const FLAG_ENCRYPTED: u16 = 1;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATED: u16 = 8;
/// Deflate can't expand data by more than about 1032:1; a larger declared size is a lie.
const MAX_DEFLATE_RATIO: usize = 1032;

/// Why an archive or one of its entries can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UiArchiveError {
    /// No end-of-central-directory record: not a zip, or truncated.
    NotAnArchive,
    /// A header or entry runs past the end of the archive.
    Truncated,
    /// A record has the wrong signature.
    BadSignature,
    /// A feature Nova's build never writes: zip64, multiple disks, encryption, or a
    /// compression method other than stored and deflate.
    Unsupported(&'static str),
    /// The entry's data doesn't inflate, has the wrong size, or fails its CRC-32.
    Corrupt(String),
}

impl fmt::Display for UiArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnArchive => f.write_str("not a zip archive (no end of central directory)"),
            Self::Truncated => f.write_str("the archive is truncated"),
            Self::BadSignature => f.write_str("a zip record has the wrong signature"),
            Self::Unsupported(what) => write!(f, "unsupported zip feature: {what}"),
            Self::Corrupt(name) => write!(f, "entry {name:?} is corrupt"),
        }
    }
}

impl std::error::Error for UiArchiveError {}

#[derive(Debug, Clone, Copy)]
struct Entry {
    deflated: bool,
    crc32: u32,
    compressed_size: usize,
    size: usize,
    local_header_offset: usize,
}

/// An opened UI archive. Opening parses the central directory once; reads are lock-free.
#[derive(Debug)]
pub struct UiArchive<'a> {
    bytes: &'a [u8],
    entries: HashMap<String, Entry>,
}

impl<'a> UiArchive<'a> {
    /// The whole archive, as it was given.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Parses the central directory. Directory entries and names that aren't UTF-8 are skipped.
    ///
    /// # Errors
    ///
    /// - [`UiArchiveError::NotAnArchive`]: no end-of-central-directory record.
    /// - [`UiArchiveError::Truncated`]: the directory runs past the end of `bytes`.
    /// - [`UiArchiveError::BadSignature`]: a directory entry has the wrong signature.
    /// - [`UiArchiveError::Unsupported`]: multiple disks, zip64, encryption, or a
    ///   compression method other than stored and deflate.
    pub fn new(bytes: &'a [u8]) -> Result<Self, UiArchiveError> {
        let end = find_end_of_central_directory(bytes)?;
        let disk = u16_at(bytes, end + 4)?;
        let directory_disk = u16_at(bytes, end + 6)?;
        let entries_on_disk = u16_at(bytes, end + 8)?;
        let entry_count = u16_at(bytes, end + 10)?;
        let directory_size = u32_at(bytes, end + 12)?;
        let directory_offset = u32_at(bytes, end + 16)?;
        if disk != 0 || directory_disk != 0 || entries_on_disk != entry_count {
            return Err(UiArchiveError::Unsupported("multiple disks"));
        }
        if entry_count == u16::MAX || directory_size == u32::MAX || directory_offset == u32::MAX {
            return Err(UiArchiveError::Unsupported("zip64"));
        }
        let directory_offset = directory_offset as usize;
        let directory_end = directory_offset
            .checked_add(directory_size as usize)
            .filter(|&directory_end| directory_end <= end)
            .ok_or(UiArchiveError::Truncated)?;

        let mut entries = HashMap::with_capacity(usize::from(entry_count));
        let mut cursor = directory_offset;
        for _ in 0..entry_count {
            if u32_at(bytes, cursor)? != CENTRAL_DIRECTORY_ENTRY {
                return Err(UiArchiveError::BadSignature);
            }
            let flags = u16_at(bytes, cursor + 8)?;
            let method = u16_at(bytes, cursor + 10)?;
            let crc32 = u32_at(bytes, cursor + 16)?;
            let compressed_size = u32_at(bytes, cursor + 20)?;
            let size = u32_at(bytes, cursor + 24)?;
            let name_len = usize::from(u16_at(bytes, cursor + 28)?);
            let extra_len = usize::from(u16_at(bytes, cursor + 30)?);
            let comment_len = usize::from(u16_at(bytes, cursor + 32)?);
            let local_header_offset = u32_at(bytes, cursor + 42)?;
            let name_start = cursor + CENTRAL_DIRECTORY_ENTRY_LEN;
            let name = slice(bytes, name_start, name_len)?;
            cursor = name_start + name_len + extra_len + comment_len;
            if cursor > directory_end {
                return Err(UiArchiveError::Truncated);
            }
            if flags & FLAG_ENCRYPTED != 0 {
                return Err(UiArchiveError::Unsupported("encryption"));
            }
            if compressed_size == u32::MAX || size == u32::MAX || local_header_offset == u32::MAX {
                return Err(UiArchiveError::Unsupported("zip64"));
            }
            let deflated = match method {
                METHOD_STORED => false,
                METHOD_DEFLATED => true,
                _ => return Err(UiArchiveError::Unsupported("compression method")),
            };
            let Ok(name) = std::str::from_utf8(name) else {
                continue;
            };
            if name.ends_with('/') {
                continue;
            }
            entries.insert(
                name.to_owned(),
                Entry {
                    deflated,
                    crc32,
                    compressed_size: compressed_size as usize,
                    size: size as usize,
                    local_header_offset: local_header_offset as usize,
                },
            );
        }
        Ok(Self { bytes, entries })
    }

    /// Number of files (directories excluded).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the archive holds no files.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// File names, in no particular order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Reads one file. `Ok(None)` when there is no such file. Stored files are borrowed
    /// from the archive; deflated ones are inflated into a new buffer.
    ///
    /// # Errors
    ///
    /// - [`UiArchiveError::BadSignature`]: the entry's local header has the wrong signature.
    /// - [`UiArchiveError::Truncated`]: its header or data runs past the end of the archive.
    /// - [`UiArchiveError::Corrupt`]: its data doesn't inflate, has the wrong size, or fails
    ///   its CRC-32.
    pub fn read(&self, name: &str) -> Result<Option<Cow<'a, [u8]>>, UiArchiveError> {
        let Some(entry) = self.entries.get(name) else {
            return Ok(None);
        };
        let corrupt = || UiArchiveError::Corrupt(name.to_owned());
        let header = entry.local_header_offset;
        if u32_at(self.bytes, header)? != LOCAL_FILE_HEADER {
            return Err(UiArchiveError::BadSignature);
        }
        let name_len = usize::from(u16_at(self.bytes, header + 26)?);
        let extra_len = usize::from(u16_at(self.bytes, header + 28)?);
        let data_start = header + LOCAL_FILE_HEADER_LEN + name_len + extra_len;
        let data = slice(self.bytes, data_start, entry.compressed_size)?;
        let contents = if entry.deflated {
            if entry.size > data.len().saturating_mul(MAX_DEFLATE_RATIO) {
                return Err(corrupt());
            }
            let inflated = miniz_oxide::inflate::decompress_to_vec_with_limit(data, entry.size)
                .map_err(|_| corrupt())?;
            Cow::Owned(inflated)
        } else {
            Cow::Borrowed(data)
        };
        if contents.len() != entry.size || crc32(&contents) != entry.crc32 {
            return Err(corrupt());
        }
        Ok(Some(contents))
    }
}

fn find_end_of_central_directory(bytes: &[u8]) -> Result<usize, UiArchiveError> {
    let last = bytes
        .len()
        .checked_sub(END_OF_CENTRAL_DIRECTORY_LEN)
        .ok_or(UiArchiveError::NotAnArchive)?;
    let first = last.saturating_sub(MAX_COMMENT_LEN);
    (first..=last)
        .rev()
        .find(|&offset| {
            u32_at(bytes, offset) == Ok(END_OF_CENTRAL_DIRECTORY)
                && u16_at(bytes, offset + 20).is_ok_and(|comment| {
                    offset + END_OF_CENTRAL_DIRECTORY_LEN + usize::from(comment) == bytes.len()
                })
        })
        .ok_or(UiArchiveError::NotAnArchive)
}

fn slice(bytes: &[u8], start: usize, len: usize) -> Result<&[u8], UiArchiveError> {
    start
        .checked_add(len)
        .and_then(|end| bytes.get(start..end))
        .ok_or(UiArchiveError::Truncated)
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, UiArchiveError> {
    let raw = slice(bytes, offset, 2)?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, UiArchiveError> {
    let raw = slice(bytes, offset, 4)?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

/// CRC-32 (IEEE 802.3), as zip uses.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &byte| {
        CRC32_TABLE[usize::from((crc as u8) ^ byte)] ^ (crc >> 8)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds an archive the way `nova_build` lays it out, so the tests don't need a zip
    /// writer. `deflate` picks the method per entry.
    pub(crate) fn archive(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for &(name, contents, deflate) in files {
            let (method, data) = if deflate {
                (
                    METHOD_DEFLATED,
                    miniz_oxide::deflate::compress_to_vec(contents, 6),
                )
            } else {
                (METHOD_STORED, contents.to_vec())
            };
            let offset = out.len() as u32;
            let crc = crc32(contents);
            out.extend_from_slice(&LOCAL_FILE_HEADER.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(contents.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&data);

            directory.extend_from_slice(&CENTRAL_DIRECTORY_ENTRY.to_le_bytes());
            directory.extend_from_slice(&[20, 3, 20, 0, 0, 0]);
            directory.extend_from_slice(&method.to_le_bytes());
            directory.extend_from_slice(&[0; 4]);
            directory.extend_from_slice(&crc.to_le_bytes());
            directory.extend_from_slice(&(data.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(contents.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&[0; 12]);
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_offset = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&END_OF_CENTRAL_DIRECTORY.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }

    #[test]
    fn reads_stored_and_deflated_entries() {
        let text = b"<!doctype html><p>hello hello hello hello</p>".repeat(20);
        let bytes = archive(&[
            ("index.html", &text, true),
            ("assets/logo.png", &[0x89, b'P', b'N', b'G', 1, 2, 3], false),
            ("assets/", b"", false),
        ]);
        let archive = UiArchive::new(&bytes).unwrap();
        assert_eq!(archive.len(), 2, "directory entries are skipped");
        assert_eq!(
            archive.read("index.html").unwrap().as_deref(),
            Some(&text[..])
        );
        let logo = archive.read("assets/logo.png").unwrap().unwrap();
        assert!(
            matches!(logo, Cow::Borrowed(_)),
            "stored entries aren't copied"
        );
        assert_eq!(&*logo, &[0x89, b'P', b'N', b'G', 1, 2, 3]);
        assert_eq!(archive.read("missing.js").unwrap(), None);
    }

    /// The writer the build uses (nova_build) and this reader agree, for both methods.
    #[test]
    fn reads_the_archive_nova_build_writes() {
        let base = std::env::temp_dir().join(format!("nova-ui-archive-{}", std::process::id()));
        let dist = base.join("dist");
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        let script = b"export const answer = 42; ".repeat(40);
        let image = [0x89, b'P', b'N', b'G', 0, 1, 2, 3, 4, 5];
        std::fs::write(dist.join("index.html"), b"<!doctype html>").unwrap();
        std::fs::write(dist.join("assets/app.js"), &script).unwrap();
        std::fs::write(dist.join("assets/logo.png"), image).unwrap();
        let zip = base.join("ui.zip");
        nova_build::write_ui_archive(&dist, &zip).unwrap();
        let bytes = std::fs::read(&zip).unwrap();
        std::fs::remove_dir_all(&base).unwrap();

        let archive = UiArchive::new(&bytes).unwrap();
        assert_eq!(archive.len(), 3);
        assert_eq!(
            archive.read("index.html").unwrap().as_deref(),
            Some(&b"<!doctype html>"[..])
        );
        let app = archive.read("assets/app.js").unwrap().unwrap();
        assert!(matches!(app, Cow::Owned(_)), "text is deflated");
        assert_eq!(&*app, &script[..]);
        let logo = archive.read("assets/logo.png").unwrap().unwrap();
        assert!(matches!(logo, Cow::Borrowed(_)), "media is stored");
        assert_eq!(&*logo, &image);
    }

    /// The fuzz seed (written by Python's zipfile, a second writer) opens and reads whole.
    #[test]
    fn reads_the_fuzz_seed_archive() {
        let seed = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/seeds/ui_archive/bundle.zip");
        let bytes = std::fs::read(seed).unwrap();
        let archive = UiArchive::new(&bytes).unwrap();
        assert_eq!(archive.len(), 3);
        for name in ["index.html", "assets/app.js", "assets/logo.png"] {
            assert!(archive.read(name).unwrap().is_some(), "{name}");
        }
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn rejects_what_nova_never_writes() {
        assert_eq!(
            UiArchive::new(b"").unwrap_err(),
            UiArchiveError::NotAnArchive
        );
        assert_eq!(
            UiArchive::new(b"PK\x03\x04 not a zip at all").unwrap_err(),
            UiArchiveError::NotAnArchive
        );

        let mut encrypted = archive(&[("a.js", b"x", false)]);
        let directory =
            encrypted.len() - END_OF_CENTRAL_DIRECTORY_LEN - CENTRAL_DIRECTORY_ENTRY_LEN - 4;
        encrypted[directory + 8] = 1;
        assert_eq!(
            UiArchive::new(&encrypted).unwrap_err(),
            UiArchiveError::Unsupported("encryption")
        );

        let mut bzip = archive(&[("a.js", b"x", false)]);
        bzip[directory + 10] = 12;
        assert_eq!(
            UiArchive::new(&bzip).unwrap_err(),
            UiArchiveError::Unsupported("compression method")
        );
    }

    #[test]
    fn damaged_entries_are_errors_not_panics() {
        let bytes = archive(&[("index.html", b"hello hello hello", true)]);
        let flip = |offset: usize| {
            let mut damaged = bytes.clone();
            damaged[offset] ^= 0x55;
            damaged
        };
        // A flipped byte in the deflated data fails inflation or the CRC.
        let damaged = flip(LOCAL_FILE_HEADER_LEN + "index.html".len() + 1);
        let archive = UiArchive::new(&damaged).unwrap();
        assert!(archive.read("index.html").is_err());

        // A declared size far beyond what the data could inflate to is refused up front.
        let mut huge = bytes.clone();
        let directory =
            huge.len() - END_OF_CENTRAL_DIRECTORY_LEN - CENTRAL_DIRECTORY_ENTRY_LEN - 10;
        huge[directory + 24..directory + 28]
            .copy_from_slice(&u32::MAX.wrapping_sub(1).to_le_bytes());
        let archive = UiArchive::new(&huge).unwrap();
        assert!(matches!(
            archive.read("index.html"),
            Err(UiArchiveError::Corrupt(_))
        ));
    }

    /// Every truncation and single-byte change of a valid archive opens or fails cleanly.
    #[test]
    fn arbitrary_damage_never_panics() {
        let bytes = archive(&[
            ("index.html", b"<html>hello hello hello</html>", true),
            ("a.png", &[1, 2, 3, 4, 5], false),
        ]);
        let exercise = |input: &[u8]| {
            if let Ok(archive) = UiArchive::new(input) {
                for name in archive.names().map(str::to_owned).collect::<Vec<_>>() {
                    let _ = archive.read(&name);
                }
            }
        };
        for len in 0..bytes.len() {
            exercise(&bytes[..len]);
        }
        for offset in 0..bytes.len() {
            for value in [0x00, 0xFF, 0x7F, 0x80] {
                let mut damaged = bytes.clone();
                damaged[offset] = value;
                exercise(&damaged);
            }
        }
    }
}
