//! The plugin's key names (plugin.toml `note_name`) as a MIDNAM document, the MIDI
//! Manufacturers Association's format for note and patch names: AU hosts read it from the
//! file `kMusicDeviceProperty_MIDIXMLNames` names, alike from Nova's AU backend and through
//! clap-wrapper's AU build (`com.freqlab.nova.midnam/1`), and LV2 hosts through the MIDNAM
//! interface of Nova's LV2 backend.

use std::fmt::Write;
use std::path::PathBuf;

use nova_plugin_api::{CurrentNoteName, Keyswitch, NoteName};

/// `names`, then each key switch's name on every key of its range that no name (on any
/// port or channel) already labels: for hosts with note names and no key switches.
pub fn with_keyswitches(
    mut names: Vec<CurrentNoteName>,
    keyswitches: &[Keyswitch],
) -> Vec<CurrentNoteName> {
    let named: Vec<i16> = names.iter().map(|name| name.key).collect();
    for keyswitch in keyswitches {
        for key in keyswitch.key_min..=keyswitch.key_max.min(127) {
            let key = i16::from(key);
            if !named.contains(&key) {
                names.push(CurrentNoteName {
                    name: keyswitch.name.to_owned(),
                    port: -1,
                    key,
                    channel: -1,
                });
            }
        }
    }
    names
}

/// The names that apply on `channel` (0..=15), for port 0: names for every channel, then the
/// channel's own, which win for the same key.
fn names_on(names: &[CurrentNoteName], channel: i16) -> Vec<(i16, &str)> {
    let mut on: Vec<(i16, &str)> = Vec::new();
    for name in names
        .iter()
        .filter(|name| name.port == -1 || name.port == 0)
    {
        if name.channel != -1 && name.channel != channel {
            continue;
        }
        match on.iter_mut().find(|(key, _)| *key == name.key) {
            Some(slot) if name.channel == channel => slot.1 = &name.name,
            Some(_) => {}
            None => on.push((name.key, &name.name)),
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
pub fn document(names: &[CurrentNoteName], manufacturer: &str, model: &str) -> String {
    let mut lists: Vec<Vec<(i16, &str)>> = Vec::new();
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

/// The path of a file holding the document for these names, written the first time they are
/// asked for. The file is named for the plugin and a hash of the document, so a change of
/// names (another version of the plugin in the same session, a plugin that renames its
/// keys) gets a file of its own and a host still reading the old one keeps it.
pub fn write(
    plugin_id: &str,
    names: &[NoteName],
    manufacturer: &str,
    model: &str,
) -> Option<PathBuf> {
    let names: Vec<CurrentNoteName> = names.iter().map(Into::into).collect();
    let document = document(&names, manufacturer, model);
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
                "the MIDI names file {} wasn't written: {error}",
                path.display()
            );
            return None;
        }
        if !written.contains(&path) {
            written.push(path.clone());
        }
    }
    drop(written);
    Some(path)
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

    fn current(names: &[NoteName]) -> Vec<CurrentNoteName> {
        names.iter().map(Into::into).collect()
    }

    #[test]
    fn a_change_of_names_gets_a_file_of_its_own() {
        let first = document(&current(&NAMES), "Freqlab", "Probe");
        let second = document(&current(&NAMES[..2]), "Freqlab", "Probe");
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
        let names = current(&NAMES);
        assert_eq!(names_on(&names, 0), [(36, "Kick")]);
        assert_eq!(names_on(&names, 9), [(36, "Low Kick"), (38, "Snare & Rim")]);
        let document = document(&names, "Freqlab", "Probe <1>");
        assert!(document.contains("<Model>Probe &lt;1&gt;</Model>"));
        assert!(document.contains("<ChannelNameSetAssign Channel=\"1\" NameSet=\"Names 1\"/>"));
        assert!(document.contains("<ChannelNameSetAssign Channel=\"10\" NameSet=\"Names 2\"/>"));
        assert!(document.contains("<Note Number=\"38\" Name=\"Snare &amp; Rim\"/>"));
        assert_eq!(document.matches("<NoteNameList").count(), 2);
    }

    #[test]
    fn key_switches_name_the_keys_the_plugin_leaves_unnamed() {
        let name = |name: &str, key: i16, channel: i16| CurrentNoteName {
            name: name.to_owned(),
            port: -1,
            key,
            channel,
        };
        let keyswitches = [
            Keyswitch {
                name: "Staccato",
                short_name: "Stacc",
                key_min: 24,
                key_max: 24,
            },
            Keyswitch {
                name: "Legato",
                short_name: "Leg",
                key_min: 25,
                key_max: 27,
            },
        ];
        let names = with_keyswitches(
            vec![name("Kick", 36, -1), name("Slide", 26, 2)],
            &keyswitches,
        );
        assert_eq!(
            names,
            [
                name("Kick", 36, -1),
                name("Slide", 26, 2),
                name("Staccato", 24, -1),
                name("Legato", 25, -1),
                name("Legato", 27, -1),
            ]
        );
        assert_eq!(with_keyswitches(Vec::new(), &[]), []);
    }
}
