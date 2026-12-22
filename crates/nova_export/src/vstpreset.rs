//! `.vstpreset` factory presets: the VST 3 SDK's preset file (`public.sdk/source/vst/
//! vstpresetfile.h`) with the component state (`Comp`) and a MediaBay `Info` chunk.
//!
//! ```text
//! 'VST3'  version (i32, 1)  class ID (32 ASCII hex)  chunk list offset (i64)
//! chunk data ...
//! 'List'  count (i32)  then per chunk: ID (4 bytes) offset (i64) size (i64)
//! ```
//!
//! Everything is little-endian. There's no `Cont` chunk: the SDK's `loadPreset` hands
//! the component state to the controller (`setComponentState`) when it is missing, which
//! is all Nova's controller needs.
//!
//! The `Info` chunk is MediaBay's XML: `<MetaInfo>` with one `<Attribute id value type
//! flags>` per field. The IDs are the SDK's `PresetAttributes` (`PlugInName`,
//! `PlugInCategory`, `MusicalInstrument`, `MusicalCharacter`, `Name`) plus MediaBay's
//! `MediaType`, `PlugInVendor`, `MediaAuthor` and `MediaComment`.

use std::path::{Path, PathBuf};

use nova_manifest::mediabay;

use crate::{ExportPreset, PluginExport, Result, write_file, xml_escape};

const HEADER_ID: &[u8; 4] = b"VST3";
const LIST_ID: &[u8; 4] = b"List";
/// `kComponentState`.
pub const COMPONENT_CHUNK: [u8; 4] = *b"Comp";
/// `kMetaInfo`.
pub const INFO_CHUNK: [u8; 4] = *b"Info";
const FORMAT_VERSION: i32 = 1;
const CLASS_ID_SIZE: usize = 32;
const HEADER_SIZE: usize = 4 + 4 + CLASS_ID_SIZE + 8;

/// Writes `<out>/<vendor>/<plugin>/<preset>.vstpreset` for every factory preset: the
/// folders VST3 hosts read (`VST3 Presets/<vendor>/<plugin>`).
pub(crate) fn export(plugin: &PluginExport, out: &Path) -> Result<Vec<PathBuf>> {
    let dir = out
        .join(crate::file_name(&plugin.vendor))
        .join(crate::file_name(&plugin.name));
    plugin
        .presets
        .iter()
        .zip(plugin.preset_file_names())
        .map(|(preset, name)| {
            write_file(
                &dir.join(format!("{name}.vstpreset")),
                &write(plugin, preset),
            )
        })
        .collect()
}

/// The `.vstpreset` file of `preset`.
pub fn write(plugin: &PluginExport, preset: &ExportPreset) -> Vec<u8> {
    let info = meta_info(plugin, preset);
    let chunks: [([u8; 4], &[u8]); 2] = [
        (COMPONENT_CHUNK, &preset.state),
        (INFO_CHUNK, info.as_bytes()),
    ];
    let mut out = Vec::new();
    out.extend_from_slice(HEADER_ID);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(plugin.vst3_class_id.as_bytes());
    // The list offset, filled in once the chunks are written.
    out.extend_from_slice(&0_i64.to_le_bytes());
    let mut entries = Vec::new();
    for (id, data) in chunks {
        entries.push((id, out.len() as i64, data.len() as i64));
        out.extend_from_slice(data);
    }
    let list_offset = out.len() as i64;
    out[HEADER_SIZE - 8..HEADER_SIZE].copy_from_slice(&list_offset.to_le_bytes());
    out.extend_from_slice(LIST_ID);
    out.extend_from_slice(&(entries.len() as i32).to_le_bytes());
    for (id, offset, size) in entries {
        out.extend_from_slice(&id);
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
    }
    out
}

/// The MediaBay `Info` chunk.
pub fn meta_info(plugin: &PluginExport, preset: &ExportPreset) -> String {
    const PROTECTED: &str = "writeProtected";
    let mut attributes: Vec<(&str, String, &str)> = vec![
        ("MediaType", "VstPreset".into(), PROTECTED),
        ("PlugInName", plugin.name.clone(), PROTECTED),
        ("PlugInCategory", plugin.vst3_category.clone(), PROTECTED),
        ("PlugInVendor", plugin.vendor.clone(), PROTECTED),
        ("Name", preset.name.clone(), ""),
    ];
    if mediabay::INSTRUMENTS.contains(&preset.category.as_str()) {
        attributes.push(("MusicalInstrument", preset.category.clone(), ""));
    }
    if !preset.tags.is_empty() {
        attributes.push(("MusicalCharacter", preset.tags.join("|"), ""));
    }
    if !preset.author.is_empty() {
        attributes.push(("MediaAuthor", preset.author.clone(), ""));
    }
    if !preset.comment.is_empty() {
        attributes.push(("MediaComment", preset.comment.clone(), ""));
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<MetaInfo>\n");
    for (id, value, flags) in attributes {
        xml.push_str(&format!(
            "\t<Attribute id=\"{id}\" value=\"{}\" type=\"string\" flags=\"{flags}\"></Attribute>\n",
            xml_escape(&value)
        ));
    }
    xml.push_str("</MetaInfo>\n");
    xml
}

/// A `.vstpreset` read back: its class ID and chunks, borrowed from the file's bytes
/// (chunk list entries may overlap, so nothing is copied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VstPresetFile<'a> {
    /// The header's class ID: 32 ASCII hex digits.
    pub class_id: &'a str,
    /// Each chunk list entry's ID and data, in list order.
    pub chunks: Vec<([u8; 4], &'a [u8])>,
}

impl<'a> VstPresetFile<'a> {
    /// The data of the first chunk with `id`; `None` when the file has none.
    pub fn chunk(&self, id: [u8; 4]) -> Option<&'a [u8]> {
        self.chunks
            .iter()
            .find(|(chunk, _)| *chunk == id)
            .map(|(_, data)| *data)
    }
}

/// Reads a `.vstpreset` as the SDK's `PresetFile::readChunkList` does; `None` for
/// anything malformed (bad IDs, offsets or sizes outside the file).
pub fn parse(bytes: &[u8]) -> Option<VstPresetFile<'_>> {
    let i32_at = |at: usize| Some(i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let i64_at = |at: usize| Some(i64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    if bytes.get(..4)? != HEADER_ID || i32_at(4)? < 1 {
        return None;
    }
    let class_id = std::str::from_utf8(bytes.get(8..8 + CLASS_ID_SIZE)?).ok()?;
    let list = usize::try_from(i64_at(HEADER_SIZE - 8)?).ok()?;
    if bytes.get(list..list + 4)? != LIST_ID {
        return None;
    }
    let count = usize::try_from(i32_at(list + 4)?).ok()?;
    let mut chunks = Vec::with_capacity(count.min(64));
    for index in 0..count {
        let entry = list + 8 + index * 20;
        let id: [u8; 4] = bytes.get(entry..entry + 4)?.try_into().ok()?;
        let offset = usize::try_from(i64_at(entry + 4)?).ok()?;
        let size = usize::try_from(i64_at(entry + 12)?).ok()?;
        let data = bytes.get(offset..offset.checked_add(size)?)?;
        chunks.push((id, data));
    }
    Some(VstPresetFile { class_id, chunks })
}
