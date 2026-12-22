//! REAPER FX chains (`.RfxChain`): the plugin with one preset's state, as a VST3 and as a
//! CLAP chain.
//!
//! REAPER doesn't document the format. What's written here matches FX chains and
//! projects REAPER itself saved, and published readers of them.
//!
//! A VST3 block:
//!
//! ```text
//! <VST "VST3: Name (Vendor)" Name.vst3 0 "" <id>{<class ID>} ""
//!   <header: id, 0xFEED5EEE, input and output pin masks, state size, 1, 0xFFFF>
//!   <state: component size, 1, component state, controller size, controller flag>
//!   <program: "\0" name "\0" 0x10>
//! >
//! ```
//!
//! Each part is base64 on its own lines (at most 128 characters, so each line decodes on
//! its own). `<id>` is the 31-bit FNV-1a hash of the class ID in COM byte order. A CLAP
//! block holds the plugin's state as base64 in a `<STATE` block.

// The sources: REAPER-saved chains and projects published in a plugin framework's example
// projects (<https://github.com/iPlug2/iPlug2>) and in reaper-analog-obsession-ui, that
// framework's `duplicate.py` (the VST3 ID hash) and scythe's REAPER reader (Apache-2.0).

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::{ExportPreset, PluginExport, Result, write_file};

/// `0xFEED5EEE`: a VST3 plugin's header (VST 2's is `0xFEED5EEF`).
const VST3_MAGIC: u32 = 0xfeed_5eee;
/// The header's last field for a VST3 plugin.
const VST3_HEADER_FLAGS: u32 = 0x0000_ffff;
/// REAPER's base64 lines are at most this long.
const LINE: usize = 128;

/// Writes `<out>/<plugin>/VST3/<preset>.RfxChain` and `.../CLAP/<preset>.RfxChain`.
pub(crate) fn export(plugin: &PluginExport, out: &Path) -> Result<Vec<PathBuf>> {
    let dir = out.join(crate::file_name(&plugin.name));
    let mut written = Vec::new();
    for (preset, name) in plugin.presets.iter().zip(plugin.preset_file_names()) {
        written.push(write_file(
            &dir.join("VST3").join(format!("{name}.RfxChain")),
            vst3_chain(plugin, preset).as_bytes(),
        )?);
        written.push(write_file(
            &dir.join("CLAP").join(format!("{name}.RfxChain")),
            clap_chain(plugin, preset).as_bytes(),
        )?);
    }
    Ok(written)
}

/// REAPER's 32-bit ID for a VST3 class: FNV-1a over the class ID's 16 bytes in COM order
/// (the first three fields little-endian), top bit cleared.
pub fn reaper_vst3_id(class_id: &str) -> u32 {
    let bytes: Vec<u8> = (0..16)
        .filter_map(|index| u8::from_str_radix(class_id.get(index * 2..index * 2 + 2)?, 16).ok())
        .collect();
    let mut com = bytes;
    if com.len() == 16 {
        com[0..4].reverse();
        com[4..6].reverse();
        com[6..8].reverse();
    }
    nova_params::fnv1a_32_bytes(&com) & 0x7fff_ffff
}

/// The VST3 FX chain of `preset`.
pub fn vst3_chain(plugin: &PluginExport, preset: &ExportPreset) -> String {
    let id = reaper_vst3_id(&plugin.vst3_class_id);
    let (inputs, outputs) = plugin.main_channels;
    // REAPER's VST3 state: the component state with its size and a 1, then the controller
    // state the same way (an empty one: size 0, flag 0).
    let mut state = Vec::with_capacity(preset.state.len() + 16);
    state.extend_from_slice(&(preset.state.len() as u32).to_le_bytes());
    state.extend_from_slice(&1_u32.to_le_bytes());
    state.extend_from_slice(&preset.state);
    state.extend_from_slice(&0_u32.to_le_bytes());
    state.extend_from_slice(&0_u32.to_le_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&id.to_le_bytes());
    header.extend_from_slice(&VST3_MAGIC.to_le_bytes());
    for channels in [inputs, outputs] {
        // One pin per channel, pin n on track channel n.
        header.extend_from_slice(&channels.to_le_bytes());
        for pin in 0..channels.min(64) {
            header.extend_from_slice(&(1_u64 << pin).to_le_bytes());
        }
    }
    header.extend_from_slice(&(state.len() as u32).to_le_bytes());
    header.extend_from_slice(&1_u32.to_le_bytes());
    header.extend_from_slice(&VST3_HEADER_FLAGS.to_le_bytes());
    // The program: no name.
    let program = [0, 0, 0x10, 0, 0, 0];
    let file = format!("{}.vst3", plugin.bundle_name);
    let mut text = String::from("BYPASS 0 0 0\n");
    text.push_str(&format!(
        "<VST {} {} 0 \"\" {id}{{{}}} \"\"\n",
        quote(&format!("VST3: {} ({})", plugin.name, plugin.vendor)),
        quote(&file),
        plugin.vst3_class_id,
    ));
    for part in [&header[..], &state, &program] {
        push_base64(&mut text, part, "  ");
    }
    text.push_str(">\n");
    push_footer(&mut text, plugin, preset, "vst3");
    text
}

/// The CLAP FX chain of `preset`.
pub fn clap_chain(plugin: &PluginExport, preset: &ExportPreset) -> String {
    let mut text = String::from("BYPASS 0 0 0\n");
    text.push_str(&format!(
        "<CLAP {} {} \"\"\n  CFG 4 0 0 \"\"\n  <STATE\n",
        quote(&format!("CLAP: {} ({})", plugin.name, plugin.vendor)),
        quote(&plugin.id),
    ));
    push_base64(&mut text, &preset.state, "    ");
    text.push_str("  >\n>\n");
    push_footer(&mut text, plugin, preset, "clap");
    text
}

fn push_base64(text: &mut String, bytes: &[u8], indent: &str) {
    let encoded = STANDARD.encode(bytes);
    // Base64 is ASCII, so any byte offset is a character boundary.
    let mut rest = encoded.as_str();
    while !rest.is_empty() {
        let (line, tail) = rest.split_at(rest.len().min(LINE));
        text.push_str(indent);
        text.push_str(line);
        text.push('\n');
        rest = tail;
    }
}

/// `FXID` (a GUID per FX instance, made stable here so exports are reproducible) and
/// `WAK` (wants all keyboard input: off).
fn push_footer(text: &mut String, plugin: &PluginExport, preset: &ExportPreset, format: &str) {
    let uuid = nova_manifest::vst3::name_uuid(&format!("{}/{}/{format}", plugin.id, preset.key));
    let hex = nova_manifest::vst3::class_id_string(uuid);
    text.push_str(&format!(
        "FXID {{{}-{}-{}-{}-{}}}\nWAK 0 0\n",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ));
}

/// A token as REAPER writes it: quoted when it has a space or a quote of its kind, with
/// the first quote character the text doesn't contain.
fn quote(token: &str) -> String {
    if !token.is_empty() && !token.contains([' ', '"', '\'', '`']) {
        return token.to_string();
    }
    let mark = ['"', '\'', '`']
        .into_iter()
        .find(|mark| !token.contains(*mark))
        .unwrap_or('"');
    let clean: String = token.chars().filter(|c| *c != mark).collect();
    format!("{mark}{clean}{mark}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vst3_id_matches_what_reaper_saved() {
        // From REAPER-saved FX chains (Analog Obsession's Rare and SSQ) and a plugin
        // framework's example project.
        assert_eq!(
            reaper_vst3_id("F2AEE70D00DE4F4E416E6F6252415231"),
            1_309_226_158
        );
        assert_eq!(
            reaper_vst3_id("F2AEE70D00DE4F4E416E6F6253535131"),
            572_469_438
        );
        assert_eq!(
            reaper_vst3_id("F2AEE70D00DE4F4E41636D6547683845"),
            751_490_182
        );
    }

    #[test]
    fn tokens_are_quoted_like_reaper_quotes_them() {
        assert_eq!(quote("Gain.vst3"), "Gain.vst3");
        assert_eq!(quote("Nova Gain.vst3"), "\"Nova Gain.vst3\"");
        assert_eq!(quote("Say \"hi\""), "'Say \"hi\"'");
        assert_eq!(quote(""), "\"\"");
    }
}
