//! CLAP note-name: the names the plugin gives keys (drum pads, articulations), with its
//! key switches named on keys it leaves unnamed. CLAP has no key-switch extension; piano
//! rolls show note names.

use clap_sys::ext::note_name::{clap_note_name, clap_plugin_note_name};
use clap_sys::plugin::clap_plugin;
use nova_plugin_api::{CurrentNoteName, Keyswitch};

use super::ffi::{ffi_bool, ffi_u32, fill_c_char_array};
use super::{PluginInstanceState, PluginRuntime, Via};

pub(super) static NOTE_NAME: clap_plugin_note_name = clap_plugin_note_name {
    count: Some(note_name_count),
    get: Some(note_name_get),
};

/// Offered to a plugin with note names or key switches.
pub(super) fn provided(runtime: &PluginRuntime) -> bool {
    runtime.note_name.is_some() || !runtime.keyswitches.is_empty()
}

/// The plugin's note names as they are now, for `callback`, then its key switches on the
/// keys none of them names; none before `plugin.init`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn note_names(plugin: *const clap_plugin, callback: &str) -> Vec<CurrentNoteName> {
    // SAFETY: guaranteed by the caller.
    let Some((_, runtime)) =
        (unsafe { PluginInstanceState::initialized(plugin, callback, Via::MainThread) })
    else {
        return Vec::new();
    };
    let names = runtime
        .note_name
        .as_ref()
        .map_or_else(Vec::new, |extension| extension.current_names());
    with_keyswitches(names, runtime.keyswitches)
}

/// `names`, then each key switch's name on every key of its range that no name (on any
/// port or channel) already labels.
fn with_keyswitches(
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

unsafe extern "C" fn note_name_count(plugin: *const clap_plugin) -> u32 {
    // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
    ffi_u32(|| unsafe { note_names(plugin, "note_name.count") }.len() as u32)
}

unsafe extern "C" fn note_name_get(
    plugin: *const clap_plugin,
    index: u32,
    note_name: *mut clap_note_name,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let names = unsafe { note_names(plugin, "note_name.get") };
        let Some(source) = names.get(index as usize) else {
            log::warn!("note_name.get: invalid index={index}");
            return false;
        };
        // SAFETY: the host's `clap_note_name` to fill, writable for the call, or null.
        let Some(target) = (unsafe { note_name.as_mut() }) else {
            log::warn!("note_name.get: null output pointer");
            return false;
        };
        fill_c_char_array(&mut target.name, &source.name);
        target.port = source.port;
        target.key = source.key;
        target.channel = source.channel;
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(name: &str, key: i16, channel: i16) -> CurrentNoteName {
        CurrentNoteName {
            name: name.to_owned(),
            port: -1,
            key,
            channel,
        }
    }

    #[test]
    fn key_switches_name_the_keys_the_plugin_leaves_unnamed() {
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
