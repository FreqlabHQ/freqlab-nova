//! `kMusicDeviceProperty_MIDIXMLNames`: the plugin's key names (plugin.toml `note_name`) as a
//! MIDNAM document, the MIDI Manufacturers Association's format for note and patch names,
//! which hosts read from the URL the unit answers.

use std::fmt::Write;
use std::path::PathBuf;

use nova_plugin_api::NoteName;
use objc2_core_foundation::{CFRetained, CFURL};

/// The names that apply on `channel` (0..=15), for port 0: names for every channel, then the
/// channel's own, which win for the same key.
fn names_on(names: &[NoteName], channel: i16) -> Vec<(i16, &'static str)> {
    let mut on: Vec<(i16, &'static str)> = Vec::new();
    for name in names
        .iter()
        .filter(|name| name.port == -1 || name.port == 0)
    {
        if name.channel != -1 && name.channel != channel {
            continue;
        }
        match on.iter_mut().find(|(key, _)| *key == name.key) {
            Some(slot) if name.channel == channel => slot.1 = name.name,
            Some(_) => {}
            None => on.push((name.key, name.name)),
        }
    }
    on.sort_by_key(|(key, _)| *key);
    on
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The MIDNAM document: one name set per distinct list of names, assigned to the channels
/// that share it.
pub(crate) fn document(names: &[NoteName], manufacturer: &str, model: &str) -> String {
    let mut lists: Vec<Vec<(i16, &'static str)>> = Vec::new();
    let mut list_of_channel = [0usize; 16];
    for (channel, list) in list_of_channel.iter_mut().enumerate() {
        let on = names_on(names, channel as i16);
        *list = match lists.iter().position(|known| *known == on) {
            Some(index) => index,
            None => {
                lists.push(on);
                lists.len() - 1
            }
        };
    }
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE MIDINameDocument PUBLIC \"-//MIDI Manufacturers Association//DTD MIDINameDocument 1.0//EN\" \"http://www.midi.org/dtds/MIDINameDocument10.dtd\">\n\
         <MIDINameDocument>\n  <Author>Nova</Author>\n  <MasterDeviceNames>\n",
    );
    let _ = writeln!(
        out,
        "    <Manufacturer>{}</Manufacturer>",
        escape(manufacturer)
    );
    let _ = writeln!(out, "    <Model>{}</Model>", escape(model));
    out.push_str("    <CustomDeviceMode Name=\"Default\">\n      <ChannelNameSetAssignments>\n");
    for (channel, list) in list_of_channel.iter().enumerate() {
        let _ = writeln!(
            out,
            "        <ChannelNameSetAssign Channel=\"{}\" NameSet=\"Names {}\"/>",
            channel + 1,
            list + 1
        );
    }
    out.push_str("      </ChannelNameSetAssignments>\n    </CustomDeviceMode>\n");
    for (index, list) in lists.iter().enumerate() {
        let _ = writeln!(out, "    <ChannelNameSet Name=\"Names {}\">", index + 1);
        out.push_str("      <AvailableForChannels>\n");
        for (channel, assigned) in list_of_channel.iter().enumerate() {
            let _ = writeln!(
                out,
                "        <AvailableChannel Channel=\"{}\" Available=\"{}\"/>",
                channel + 1,
                *assigned == index
            );
        }
        out.push_str("      </AvailableForChannels>\n");
        let _ = writeln!(
            out,
            "      <UsesNoteNameList Name=\"Notes {}\"/>\n    </ChannelNameSet>",
            index + 1
        );
        let _ = writeln!(out, "    <NoteNameList Name=\"Notes {}\">", index + 1);
        for (key, name) in list {
            let _ = writeln!(
                out,
                "      <Note Number=\"{key}\" Name=\"{}\"/>",
                escape(name)
            );
        }
        out.push_str("    </NoteNameList>\n");
    }
    out.push_str("  </MasterDeviceNames>\n</MIDINameDocument>\n");
    out
}

/// Documents already on disk, by path.
static WRITTEN: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// The URL of a file holding the document for these names, written the first time they are
/// asked for. The file is named for the plugin and a hash of the document, so a change of
/// names (another version of the plugin in the same session, a plugin that renames its
/// keys) gets a file of its own and a host still reading the old one keeps it.
pub(crate) fn write(
    plugin_id: &str,
    names: &[NoteName],
    manufacturer: &str,
    model: &str,
) -> Option<CFRetained<CFURL>> {
    let document = document(names, manufacturer, model);
    let path = path_for(plugin_id, &document);
    let mut written = WRITTEN.lock();
    // The system clears its temporary directory under long-running hosts.
    if !written.contains(&path) || !path.exists() {
        let stored = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, &document));
        if let Err(error) = stored {
            log::warn!(
                "au: the MIDI names file {} wasn't written: {error}",
                path.display()
            );
            return None;
        }
        if !written.contains(&path) {
            written.push(path.clone());
        }
    }
    drop(written);
    CFURL::from_file_path(&path)
}

/// Where `document` for `plugin_id` is kept.
fn path_for(plugin_id: &str, document: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let plugin: String = plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    document.hash(&mut hasher);
    std::env::temp_dir()
        .join("nova-midnam")
        .join(format!("{plugin}-{:016x}.midnam", hasher.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [NoteName; 3] = [
        NoteName {
            name: "Kick",
            port: -1,
            key: 36,
            channel: -1,
        },
        NoteName {
            name: "Snare & Rim",
            port: -1,
            key: 38,
            channel: 9,
        },
        NoteName {
            name: "Low Kick",
            port: -1,
            key: 36,
            channel: 9,
        },
    ];

    #[test]
    fn a_change_of_names_gets_a_file_of_its_own() {
        let first = document(&NAMES, "Freqlab", "Probe");
        let second = document(&NAMES[..2], "Freqlab", "Probe");
        assert_eq!(
            path_for("com.x/probe", &first),
            path_for("com.x/probe", &first)
        );
        assert_ne!(
            path_for("com.x/probe", &first),
            path_for("com.x/probe", &second)
        );
        let name = path_for("com.x/probe", &first);
        let name = name.file_name().and_then(|name| name.to_str()).unwrap();
        assert!(name.starts_with("com.x_probe-") && name.ends_with(".midnam"));
    }

    #[test]
    fn channels_with_their_own_names_get_their_own_name_set() {
        assert_eq!(names_on(&NAMES, 0), [(36, "Kick")]);
        assert_eq!(names_on(&NAMES, 9), [(36, "Low Kick"), (38, "Snare & Rim")]);
        let document = document(&NAMES, "Freqlab", "Probe <1>");
        assert!(document.contains("<Model>Probe &lt;1&gt;</Model>"));
        assert!(document.contains("<ChannelNameSetAssign Channel=\"1\" NameSet=\"Names 1\"/>"));
        assert!(document.contains("<ChannelNameSetAssign Channel=\"10\" NameSet=\"Names 2\"/>"));
        assert!(document.contains("<Note Number=\"38\" Name=\"Snare &amp; Rim\"/>"));
        assert_eq!(document.matches("<NoteNameList").count(), 2);
    }
}
