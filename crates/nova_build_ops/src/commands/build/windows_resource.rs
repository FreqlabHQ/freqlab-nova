//! The resources every Windows binary Nova builds carries: version information (Explorer's
//! Properties > Details, Task Manager's description) and, in a standalone app, its icon
//! ([`super::app_icon`]).
//!
//! They are written here as a compiled resource file (`.res`), which the MSVC linker takes
//! as an input beside the object files: `-C link-arg=<file>` for the Rust builds, and a link
//! input of each clap-wrapper target for CMake. No resource compiler is needed. The file
//! is named after a hash of its contents, so a new icon or version is a new linker argument,
//! and cargo and CMake link again.

use std::ffi::OsString;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use super::app_icon::Picture;
use crate::Result;
use crate::context::BuildContext;
use crate::metadata::PluginProductMetadata;
use crate::targets::Platform;

/// What a binary is, which decides its resources.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Binary<'a> {
    /// The plugin library of every format: the package's name and version.
    Plugins,
    /// `plugin`'s standalone app: its name and version, and its icon.
    App(&'a PluginProductMetadata),
}

/// The resource file for `binary` in a Windows build, written to `nova/windows-resources`.
/// `None` on other platforms.
pub(crate) fn resource_file(ctx: &BuildContext, binary: Binary<'_>) -> Result<Option<PathBuf>> {
    if ctx.platform != Platform::Windows {
        return Ok(None);
    }
    let metadata = &ctx.metadata;
    let (file_type, description, product, icon) = match binary {
        Binary::Plugins => (
            FileType::Library,
            metadata.bundle_name.as_str(),
            metadata.bundle_name.as_str(),
            None,
        ),
        Binary::App(plugin) => (
            FileType::App,
            plugin.standalone_name.as_str(),
            plugin.plugin_name.as_str(),
            Picture::of(ctx, plugin)?,
        ),
    };
    let info = VersionInfo {
        file_type,
        version: numeric_version(&metadata.version),
        strings: vec![
            ("CompanyName", metadata.company_name.clone()),
            ("FileDescription", description.to_string()),
            ("FileVersion", metadata.version.clone()),
            ("LegalCopyright", metadata.copyright.clone()),
            ("ProductName", product.to_string()),
            ("ProductVersion", metadata.version.clone()),
        ],
    };
    let bytes = res(&info, icon.as_ref())?;
    let hash = Sha256::digest(&bytes);
    let name: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    let dir = ctx.nova_dir().join("windows-resources");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.res"));
    if !path.is_file() {
        std::fs::write(&path, bytes)?;
    }
    Ok(Some(path))
}

/// The rustc arguments that link `binary`'s resources, after a `cargo rustc`'s `--`.
pub(crate) fn link_args(ctx: &BuildContext, binary: Binary<'_>) -> Result<Vec<OsString>> {
    Ok(resource_file(ctx, binary)?
        .map(|path| {
            let mut arg = OsString::from("link-arg=");
            arg.push(path);
            vec![OsString::from("-C"), arg]
        })
        .unwrap_or_default())
}

/// A version's four numbers: `1.2.3-beta.1` is 1.2.3.0. Numbers past 65535 are capped.
fn numeric_version(version: &str) -> [u16; 4] {
    let release = version.split(['-', '+']).next().unwrap_or_default();
    let mut numbers = [0; 4];
    for (slot, part) in numbers.iter_mut().zip(release.split('.')) {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        *slot = digits.parse::<u64>().map_or(0, |n| n.min(65535) as u16);
    }
    numbers
}

#[derive(Debug, Clone, Copy)]
enum FileType {
    App,
    Library,
}

struct VersionInfo {
    file_type: FileType,
    version: [u16; 4],
    strings: Vec<(&'static str, String)>,
}

/// US English, the language of the strings, with code page 1200 (UTF-16).
const LANGUAGE: u16 = 0x0409;
const CODE_PAGE: u16 = 1200;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;

/// The icon sizes a program carries, for the shell's views at each display scale.
const ICON_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// The `.res` file: version information, and the icon's images (PNG, which Windows reads
/// in icons at every size) and the group that lists them.
fn res(info: &VersionInfo, icon: Option<&Picture>) -> Result<Vec<u8>> {
    // A file starts with an empty entry, which marks it as 32-bit.
    let mut out = Vec::new();
    for word in [0u32, 32, 0xFFFF, 0xFFFF, 0, 0, 0, 0] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    if let Some(icon) = icon {
        let mut group = Vec::new();
        let sizes: Vec<u32> = ICON_SIZES
            .into_iter()
            .filter(|&size| size <= icon.size())
            .collect();
        for word in [0u16, 1, sizes.len() as u16] {
            group.extend_from_slice(&word.to_le_bytes());
        }
        for (index, size) in sizes.into_iter().enumerate() {
            let id = index as u16 + 1;
            let image = icon.scaled(size).png()?;
            // A byte each for width and height, where 0 means 256.
            let side = if size >= 256 { 0 } else { size as u8 };
            group.extend_from_slice(&[side, side, 0, 0]);
            group.extend_from_slice(&1u16.to_le_bytes());
            group.extend_from_slice(&32u16.to_le_bytes());
            group.extend_from_slice(&(image.len() as u32).to_le_bytes());
            group.extend_from_slice(&id.to_le_bytes());
            entry(&mut out, RT_ICON, id, 0x1010, &image);
        }
        entry(&mut out, RT_GROUP_ICON, 1, 0x1030, &group);
    }
    entry(&mut out, RT_VERSION, 1, 0x0030, &version_info(info));
    Ok(out)
}

/// One resource: its header (type and name as numbers), then its data, padded to 4 bytes.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    for word in [0xFFFF, kind, 0xFFFF, name] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&LANGUAGE.to_le_bytes());
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(data);
    pad(out);
}

fn pad(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// A block of a version resource: its length, its value's length (`value_length`, in
/// words for text, in bytes otherwise), whether the value is text, its key, then its value
/// and its children, each starting on a 4-byte boundary.
fn block(key: &str, value: &[u8], value_length: u16, text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0, 0];
    out.extend_from_slice(&value_length.to_le_bytes());
    out.extend_from_slice(&u16::from(text).to_le_bytes());
    out.extend_from_slice(&utf16(key));
    pad(&mut out);
    out.extend_from_slice(value);
    for child in children {
        pad(&mut out);
        out.extend_from_slice(child);
    }
    let length = (out.len() as u16).to_le_bytes();
    out[..2].copy_from_slice(&length);
    out
}

/// `VS_VERSIONINFO`: the numbers (`VS_FIXEDFILEINFO`), then the strings.
fn version_info(info: &VersionInfo) -> Vec<u8> {
    let [a, b, c, d] = info.version.map(u32::from);
    let file_type = match info.file_type {
        FileType::App => 1,
        FileType::Library => 2,
    };
    let mut fixed = Vec::new();
    for word in [
        0xFEEF_04BD,   // signature
        0x0001_0000,   // structure version
        (a << 16) | b, // file version
        (c << 16) | d,
        (a << 16) | b, // product version
        (c << 16) | d,
        0x3F,        // the flags below that are meaningful: all
        0,           // flags: a release
        0x0004_0004, // 32-bit Windows (VOS_NT_WINDOWS32)
        file_type,
        0, // subtype
        0, // date
        0,
    ] {
        fixed.extend_from_slice(&u32::to_le_bytes(word));
    }
    let strings: Vec<Vec<u8>> = info
        .strings
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| {
            let text = utf16(value);
            block(key, &text, (text.len() / 2) as u16, true, &[])
        })
        .collect();
    let table = block(
        &format!("{LANGUAGE:04X}{CODE_PAGE:04X}"),
        &[],
        0,
        true,
        &strings,
    );
    let string_file_info = block("StringFileInfo", &[], 0, true, &[table]);
    let translation: Vec<u8> = [LANGUAGE, CODE_PAGE]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    let var = block("Translation", &translation, 4, false, &[]);
    let var_file_info = block("VarFileInfo", &[], 0, true, &[var]);
    block(
        "VS_VERSION_INFO",
        &fixed,
        fixed.len() as u16,
        false,
        &[string_file_info, var_file_info],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> VersionInfo {
        VersionInfo {
            file_type: FileType::App,
            version: numeric_version("1.2.3"),
            strings: vec![
                ("CompanyName", "Freqlab".into()),
                ("FileDescription", "Gain Standalone".into()),
                ("LegalCopyright", String::new()),
            ],
        }
    }

    /// The (type, name, data) of each entry of a `.res` file, checking each header.
    fn entries(file: &[u8]) -> Vec<(u16, u16, Vec<u8>)> {
        let word = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
        let dword = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        let mut found = Vec::new();
        let mut at = 0;
        while at < file.len() {
            let size = dword(at) as usize;
            assert_eq!(dword(at + 4), 32);
            assert_eq!((word(at + 8), word(at + 12)), (0xFFFF, 0xFFFF));
            let data = file[at + 32..at + 32 + size].to_vec();
            found.push((word(at + 10), word(at + 14), data));
            at += 32 + size.div_ceil(4) * 4;
        }
        assert_eq!(at, file.len());
        found
    }

    #[test]
    fn versions_keep_their_four_numbers_and_drop_the_rest() {
        assert_eq!(numeric_version("1.2.3"), [1, 2, 3, 0]);
        assert_eq!(numeric_version("0.10.0-beta.4"), [0, 10, 0, 0]);
        assert_eq!(numeric_version("2.0.0.7+build.9"), [2, 0, 0, 7]);
        assert_eq!(numeric_version("70000.x"), [65535, 0, 0, 0]);
        assert_eq!(numeric_version(""), [0; 4]);
    }

    #[test]
    fn a_library_carries_only_its_version_information() {
        let file = res(&info(), None).unwrap();
        let found = entries(&file);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].0, found[0].2.len()), (0, 0));
        assert_eq!((found[1].0, found[1].1), (RT_VERSION, 1));
        let version = &found[1].2;
        assert_eq!(
            u16::from_le_bytes([version[0], version[1]]) as usize,
            version.len()
        );
        let text = String::from_utf16_lossy(
            &version
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect::<Vec<_>>(),
        );
        for expected in [
            "VS_VERSION_INFO",
            "040904B0",
            // The value starts on a 4-byte boundary: one word of padding here.
            "CompanyName\0\0Freqlab\0",
            "Gain Standalone",
            "Translation",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
        // An empty copyright is left out.
        assert!(!text.contains("LegalCopyright"));
        // The numbers: signature, then 1.2 and 3.0.
        let fixed = 6 + utf16("VS_VERSION_INFO").len() + 2;
        assert_eq!(&version[fixed..fixed + 4], &0xFEEF_04BDu32.to_le_bytes());
        assert_eq!(
            &version[fixed + 8..fixed + 12],
            &((1u32 << 16) | 2).to_le_bytes()
        );
        assert_eq!(
            &version[fixed + 12..fixed + 16],
            &(3u32 << 16).to_le_bytes()
        );
    }

    #[test]
    fn an_app_carries_each_icon_size_up_to_its_pictures_and_a_group_listing_them() {
        let picture = super::super::app_icon::tests::half_red(256);
        let found = entries(&res(&info(), Some(&picture)).unwrap());
        let icons: Vec<_> = found.iter().filter(|(kind, ..)| *kind == RT_ICON).collect();
        assert_eq!(icons.len(), ICON_SIZES.len());
        assert!(
            icons
                .iter()
                .all(|(_, _, data)| data.starts_with(b"\x89PNG"))
        );
        let (_, name, group) = found
            .iter()
            .find(|(kind, ..)| *kind == RT_GROUP_ICON)
            .unwrap();
        assert_eq!(*name, 1);
        assert_eq!(&group[..6], &[0, 0, 1, 0, ICON_SIZES.len() as u8, 0]);
        // The last entry: 256 pixels (written 0), 32 bits, its size and its ID.
        let last = &group[6 + 14 * (ICON_SIZES.len() - 1)..];
        assert_eq!(&last[..4], &[0, 0, 0, 0]);
        let size = u32::from_le_bytes(last[8..12].try_into().unwrap()) as usize;
        assert_eq!(size, icons[ICON_SIZES.len() - 1].2.len());
        assert_eq!(
            u16::from_le_bytes([last[12], last[13]]),
            ICON_SIZES.len() as u16
        );
    }
}
