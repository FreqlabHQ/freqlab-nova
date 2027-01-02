//! Nova's MIDI extensions for clap-wrapper's VST3 and AU builds: the plugin's own MIDI
//! controller map and MIDI learn (VST3 `IMidiMapping` and `IMidiLearn`, AU's parameter MIDI
//! mappings) and its key switches (VST3 `IKeyswitchController`). The ABI is `crate::nova_h`.

use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;
use nova_plugin_api::{MidiController, MidiMapping};

use super::ffi::{ffi_bool, ffi_u32, fill_c_char_array};
use super::{PluginInstanceState, Via};
use crate::nova_h::{
    MIDI_CONTROLLER_CC, MIDI_CONTROLLER_CHANNEL_PRESSURE, MIDI_CONTROLLER_PITCH_BEND,
    MIDI_CONTROLLER_POLY_PRESSURE, MIDI_CONTROLLER_PROGRAM_CHANGE, NovaKeyswitch, NovaMidiMapping,
    NovaPluginKeyswitches, NovaPluginMidiLearn, NovaPluginMidiMapping,
};

/// A controller as `nova.h` names it, as the core's.
fn controller(kind: u16, number: u16) -> Option<MidiController> {
    Some(match kind {
        MIDI_CONTROLLER_CC => MidiController::Cc(u8::try_from(number).ok().filter(|n| *n < 128)?),
        MIDI_CONTROLLER_CHANNEL_PRESSURE => MidiController::ChannelPressure,
        MIDI_CONTROLLER_PITCH_BEND => MidiController::PitchBend,
        MIDI_CONTROLLER_PROGRAM_CHANGE => MidiController::ProgramChange,
        MIDI_CONTROLLER_POLY_PRESSURE => MidiController::PolyPressure,
        _ => return None,
    })
}

/// The core's controller as `nova.h` names it: its kind and number. `None` for a MIDI 2.0
/// registered or assignable controller, which the wrapper's hosts' MIDI maps (MIDI 1.0)
/// can't name; the plugin still maps it from MIDI 2.0 input itself.
fn kind_and_number(controller: MidiController) -> Option<(u16, u16)> {
    Some(match controller {
        MidiController::Cc(number) => (MIDI_CONTROLLER_CC, u16::from(number)),
        MidiController::ChannelPressure => (MIDI_CONTROLLER_CHANNEL_PRESSURE, 0),
        MidiController::PitchBend => (MIDI_CONTROLLER_PITCH_BEND, 0),
        MidiController::ProgramChange => (MIDI_CONTROLLER_PROGRAM_CHANGE, 0),
        MidiController::PolyPressure => (MIDI_CONTROLLER_POLY_PRESSURE, 0),
        MidiController::Registered { .. } | MidiController::Assignable { .. } => return None,
    })
}

fn to_c(mapping: MidiMapping) -> Option<NovaMidiMapping> {
    let (kind, number) = kind_and_number(mapping.controller)?;
    Some(NovaMidiMapping {
        channel: mapping.channel.map_or(-1, i16::from),
        kind,
        number,
        param_id: mapping.param_id,
    })
}

fn from_c(mapping: &NovaMidiMapping) -> Option<MidiMapping> {
    let channel = match mapping.channel {
        -1 => None,
        channel @ 0..=15 => Some(channel as u8),
        _ => return None,
    };
    Some(MidiMapping {
        channel,
        controller: controller(mapping.kind, mapping.number)?,
        param_id: mapping.param_id,
    })
}

pub(super) static MIDI_MAPPING: NovaPluginMidiMapping = NovaPluginMidiMapping {
    get: Some(midi_mapping_get),
    list: Some(midi_mapping_list),
};

unsafe extern "C" fn midi_mapping_get(
    plugin: *const clap_plugin,
    port: u16,
    channel: u8,
    kind: u16,
    number: u16,
    param_id: *mut clap_id,
) -> bool {
    ffi_bool(|| {
        if param_id.is_null() || channel > 15 {
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, mapping)) = (unsafe {
            PluginInstanceState::extension(plugin, "midi_mapping.get", Via::MainThread, |r| {
                r.midi_mapping.as_ref()
            })
        }) else {
            return false;
        };
        let Some(param) = controller(kind, number)
            .and_then(|controller| mapping.controller_param(port, channel, controller))
        else {
            return false;
        };
        // SAFETY: checked non-null; the wrapper's `clap_id` to fill.
        unsafe { *param_id = param };
        true
    })
}

unsafe extern "C" fn midi_mapping_list(
    plugin: *const clap_plugin,
    mappings: *mut NovaMidiMapping,
    capacity: u32,
) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, mapping)) = (unsafe {
            PluginInstanceState::extension(plugin, "midi_mapping.list", Via::MainThread, |r| {
                r.midi_mapping.as_ref()
            })
        }) else {
            return 0;
        };
        // MIDI 2.0 controllers are left out: the wrapper's hosts can't name them.
        let all: Vec<NovaMidiMapping> = mapping.mappings().into_iter().filter_map(to_c).collect();
        if !mappings.is_null() {
            for (at, one) in all.iter().take(capacity as usize).enumerate() {
                // SAFETY: the caller gives `mappings` room for `capacity` entries.
                unsafe { mappings.add(at).write(*one) };
            }
        }
        all.len() as u32
    })
}

pub(super) static MIDI_LEARN: NovaPluginMidiLearn = NovaPluginMidiLearn {
    live_controller: Some(midi_learn_live_controller),
    set: Some(midi_learn_set),
    learn: Some(midi_learn_learn),
    learning: Some(midi_learn_learning),
};

/// The plugin's MIDI learn, for `callback`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn learner<'a>(
    plugin: *const clap_plugin,
    callback: &str,
) -> Option<&'a dyn nova_plugin_api::PluginMidiLearnExtension> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |r| r.midi_learn.as_ref())
    }
    .map(|(_, learn)| learn)
}

unsafe extern "C" fn midi_learn_live_controller(
    plugin: *const clap_plugin,
    port: u16,
    channel: u8,
    kind: u16,
    number: u16,
) -> bool {
    ffi_bool(|| {
        if channel > 15 {
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(learn) = (unsafe { learner(plugin, "midi_learn.live_controller") }) else {
            return false;
        };
        controller(kind, number)
            .is_some_and(|controller| learn.on_live_controller(port, channel, controller))
    })
}

unsafe extern "C" fn midi_learn_set(
    plugin: *const clap_plugin,
    mapping: *const NovaMidiMapping,
    assign: bool,
) -> bool {
    ffi_bool(|| {
        // SAFETY: null or the wrapper's mapping for the call.
        let Some(mapping) = (unsafe { mapping.as_ref() }).and_then(from_c) else {
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(learn) = (unsafe { learner(plugin, "midi_learn.set") }) else {
            return false;
        };
        if assign {
            learn.assign(mapping)
        } else {
            learn.unassign(mapping)
        }
    })
}

unsafe extern "C" fn midi_learn_learn(plugin: *const clap_plugin, param_id: clap_id) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(learn) = (unsafe { learner(plugin, "midi_learn.learn") }) else {
            return false;
        };
        learn.learn((param_id != clap_sys::id::CLAP_INVALID_ID).then_some(param_id))
    })
}

unsafe extern "C" fn midi_learn_learning(
    plugin: *const clap_plugin,
    param_id: *mut clap_id,
) -> bool {
    ffi_bool(|| {
        if param_id.is_null() {
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(waiting) =
            (unsafe { learner(plugin, "midi_learn.learning") }).and_then(|learn| learn.learning())
        else {
            return false;
        };
        // SAFETY: checked non-null; the wrapper's `clap_id` to fill.
        unsafe { *param_id = waiting };
        true
    })
}

pub(super) static KEYSWITCHES: NovaPluginKeyswitches = NovaPluginKeyswitches {
    count: Some(keyswitches_count),
    get: Some(keyswitches_get),
};

/// Offered to an instrument with key switches (plugin.toml `[[keyswitch]]`).
pub(super) fn has_keyswitches(runtime: &super::PluginRuntime) -> bool {
    !runtime.keyswitches.is_empty()
}

unsafe extern "C" fn keyswitches_count(plugin: *const clap_plugin) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        unsafe { PluginInstanceState::initialized(plugin, "keyswitches.count", Via::MainThread) }
            .map_or(0, |(_, runtime)| runtime.keyswitches.len() as u32)
    })
}

unsafe extern "C" fn keyswitches_get(
    plugin: *const clap_plugin,
    index: u32,
    keyswitch: *mut NovaKeyswitch,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "keyswitches.get", Via::MainThread)
        }) else {
            return false;
        };
        // SAFETY: null or the wrapper's struct to fill.
        let (Some(source), Some(target)) = (runtime.keyswitches.get(index as usize), unsafe {
            keyswitch.as_mut()
        }) else {
            return false;
        };
        fill_c_char_array(&mut target.name, source.name);
        fill_c_char_array(&mut target.short_name, source.short_name);
        target.key_min = source.key_min;
        target.key_max = source.key_max;
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mappings_cross_the_abi_unchanged() {
        let mappings = [
            MidiMapping {
                channel: None,
                controller: MidiController::Cc(74),
                param_id: 3,
            },
            MidiMapping {
                channel: Some(9),
                controller: MidiController::PitchBend,
                param_id: 7,
            },
            MidiMapping {
                channel: Some(0),
                controller: MidiController::PolyPressure,
                param_id: 1,
            },
        ];
        for mapping in mappings {
            assert_eq!(to_c(mapping).as_ref().and_then(from_c), Some(mapping));
        }
        assert_eq!(to_c(mappings[0]).map(|c| c.channel), Some(-1));
    }

    #[test]
    fn controllers_out_of_range_are_refused() {
        assert_eq!(controller(MIDI_CONTROLLER_CC, 128), None);
        assert_eq!(controller(9, 0), None);
        let bad_channel = NovaMidiMapping {
            channel: 16,
            kind: MIDI_CONTROLLER_CC,
            number: 1,
            param_id: 0,
        };
        assert_eq!(from_c(&bad_channel), None);
    }
}
