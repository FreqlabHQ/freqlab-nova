//! AU's parameter MIDI mappings (`AllParameterMIDIMappings`, `Add`/`RemoveParameterMIDIMapping`,
//! `HotMapParameterMIDIMapping`): a host's view of, and its own learn for, the plugin's MIDI
//! map (`[[midi_map]]`, `[midi] learn`).

use std::ffi::c_void;
use std::sync::Arc;

use nova_plugin_api::{MidiController, MidiMapping};

use super::PropertyOut;
use crate::instance::Instance;
use crate::sys::*;

const MAPPING: usize = size_of::<AUParameterMIDIMapping>();

/// A mapping as AU describes it: the controller's status byte and number, and the channel
/// flag for every channel. `None` for a MIDI 2.0 registered or assignable controller, which
/// the struct has no status for: those mappings stay the plugin's, out of AU's list.
pub(crate) fn to_au(mapping: MidiMapping) -> Option<AUParameterMIDIMapping> {
    let channel = mapping.channel.unwrap_or(0) & 0x0f;
    let (status, data1) = match mapping.controller {
        MidiController::Cc(number) => (0xb0, number),
        MidiController::ChannelPressure => (0xd0, 0),
        MidiController::PitchBend => (0xe0, 0),
        MidiController::ProgramChange => (0xc0, 0),
        MidiController::PolyPressure => (0xa0, 0),
        MidiController::Registered { .. } | MidiController::Assignable { .. } => return None,
    };
    Some(AUParameterMIDIMapping {
        mScope: kAudioUnitScope_Global,
        mElement: 0,
        mParameterID: mapping.param_id,
        mFlags: if mapping.channel.is_none() {
            AUParameterMIDIMappingFlags::AnyChannelFlag
        } else {
            AUParameterMIDIMappingFlags(0)
        },
        mSubRangeMin: 0.0,
        mSubRangeMax: 0.0,
        mStatus: status | channel,
        mData1: data1,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
    })
}

/// The plugin's mappings AU can describe ([`to_au`]).
fn au_mappings(
    mappings: &dyn nova_plugin_api::PluginMidiMappingExtension,
) -> Vec<AUParameterMIDIMapping> {
    mappings.mappings().into_iter().filter_map(to_au).collect()
}

/// A host's mapping as the core's; `None` for a message that isn't a controller Nova maps
/// (notes: AU's `AnyNoteFlag` mappings) or for another scope.
pub(crate) fn from_au(mapping: &AUParameterMIDIMapping) -> Option<MidiMapping> {
    if mapping.mScope != kAudioUnitScope_Global {
        return None;
    }
    let controller = match mapping.mStatus & 0xf0 {
        0xb0 if mapping.mData1 < 128 => MidiController::Cc(mapping.mData1),
        0xd0 => MidiController::ChannelPressure,
        0xe0 => MidiController::PitchBend,
        0xc0 => MidiController::ProgramChange,
        0xa0 => MidiController::PolyPressure,
        _ => return None,
    };
    let any = mapping
        .mFlags
        .contains(AUParameterMIDIMappingFlags::AnyChannelFlag);
    Some(MidiMapping {
        channel: (!any).then_some(mapping.mStatus & 0x0f),
        controller,
        param_id: mapping.mParameterID,
    })
}

impl Instance {
    /// The size and writability of a mapping property; `None` when the plugin maps no MIDI.
    pub(crate) fn midi_mapping_info(&self, id: u32) -> Option<(u32, bool)> {
        let mappings = self.engine.caps.midi_mapping.as_ref()?;
        match id {
            kAudioUnitProperty_AllParameterMIDIMappings => Some((
                (au_mappings(mappings.as_ref()).len() * MAPPING) as u32,
                self.engine.caps.midi_learn.is_some(),
            )),
            kAudioUnitProperty_AddParameterMIDIMapping
            | kAudioUnitProperty_RemoveParameterMIDIMapping
            | kAudioUnitProperty_HotMapParameterMIDIMapping => {
                self.engine.caps.midi_learn.as_ref()?;
                Some((MAPPING as u32, true))
            }
            _ => None,
        }
    }

    /// Writes a mapping property into `out` and returns the bytes it took. The list is
    /// read once, here, and written only as far as the buffer goes: it may have grown
    /// since the host asked its size (a learn completes in between).
    pub(crate) fn get_midi_mappings(
        &self,
        id: u32,
        out: &mut PropertyOut,
    ) -> Result<u32, OSStatus> {
        match id {
            kAudioUnitProperty_AllParameterMIDIMappings => {
                let mappings = self
                    .engine
                    .caps
                    .midi_mapping
                    .as_ref()
                    .ok_or(kAudioUnitErr_InvalidProperty)?;
                out.put_items(&au_mappings(mappings.as_ref()))
            }
            kAudioUnitProperty_HotMapParameterMIDIMapping => {
                let param_id = self
                    .engine
                    .caps
                    .midi_learn
                    .as_ref()
                    .and_then(|learn| learn.learning())
                    .ok_or(kAudioUnitErr_InvalidPropertyValue)?;
                let waiting = to_au(MidiMapping {
                    channel: None,
                    controller: MidiController::Cc(0),
                    param_id,
                })
                .map(|mapping| AUParameterMIDIMapping {
                    mStatus: 0,
                    ..mapping
                })
                .ok_or(kAudioUnitErr_InvalidPropertyValue)?;
                out.put_items(&[waiting])
            }
            _ => Err(kAudioUnitErr_InvalidProperty),
        }
    }

    /// Sets a mapping property from the host's array of `size` bytes, and tells listeners of
    /// `AllParameterMIDIMappings` the map changed.
    ///
    /// # Safety
    ///
    /// `data` must hold `size` readable bytes.
    pub(crate) unsafe fn set_midi_mappings(
        self: &Arc<Self>,
        id: u32,
        data: *const c_void,
        size: usize,
    ) -> OSStatus {
        let Some(learn) = self.engine.caps.midi_learn.as_ref() else {
            return kAudioUnitErr_InvalidProperty;
        };
        if !size.is_multiple_of(MAPPING) {
            return kAudioUnitErr_InvalidPropertyValue;
        }
        let mappings: Vec<AUParameterMIDIMapping> = (0..size / MAPPING)
            // SAFETY: `data` holds `size` bytes (the caller's guarantee), a whole number
            // of mappings (checked above), each plain integers and floats, read unaligned.
            .map(|index| unsafe {
                data.cast::<AUParameterMIDIMapping>()
                    .add(index)
                    .read_unaligned()
            })
            .collect();
        match id {
            kAudioUnitProperty_AllParameterMIDIMappings => {
                // The list replaces the ones AU can describe; MIDI 2.0 ones aren't in it.
                if let Some(current) = self.engine.caps.midi_mapping.as_ref() {
                    for mapping in current.mappings() {
                        if !mapping.controller.is_midi2() {
                            learn.unassign(mapping);
                        }
                    }
                }
                for mapping in mappings.iter().filter_map(from_au) {
                    learn.assign(mapping);
                }
            }
            kAudioUnitProperty_AddParameterMIDIMapping => {
                for mapping in mappings.iter().filter_map(from_au) {
                    learn.assign(mapping);
                }
            }
            kAudioUnitProperty_RemoveParameterMIDIMapping => {
                for mapping in mappings.iter().filter_map(from_au) {
                    learn.unassign(mapping);
                }
            }
            kAudioUnitProperty_HotMapParameterMIDIMapping => {
                // Learn the next controller for the parameter named (AU sends no controller).
                let Some(mapping) = mappings.first() else {
                    learn.learn(None);
                    return NO_ERR;
                };
                if !learn.learn(Some(mapping.mParameterID)) {
                    return kAudioUnitErr_InvalidParameter;
                }
                return NO_ERR;
            }
            _ => return kAudioUnitErr_InvalidProperty,
        }
        self.property_changed(
            kAudioUnitProperty_AllParameterMIDIMappings,
            kAudioUnitScope_Global,
            0,
        );
        NO_ERR
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mappings_round_trip_through_aus_struct() {
        for mapping in [
            MidiMapping {
                channel: Some(9),
                controller: MidiController::Cc(74),
                param_id: 7,
            },
            MidiMapping {
                channel: None,
                controller: MidiController::PitchBend,
                param_id: 8,
            },
            // What a host reads from `AllParameterMIDIMappings` it may write back.
            MidiMapping {
                channel: Some(2),
                controller: MidiController::ProgramChange,
                param_id: 9,
            },
            MidiMapping {
                channel: None,
                controller: MidiController::PolyPressure,
                param_id: 10,
            },
        ] {
            assert_eq!(to_au(mapping).and_then(|au| from_au(&au)), Some(mapping));
        }
        let note = to_au(MidiMapping {
            channel: Some(0),
            controller: MidiController::Cc(1),
            param_id: 1,
        })
        .map(|mapping| AUParameterMIDIMapping {
            mStatus: 0x90,
            ..mapping
        })
        .unwrap();
        assert_eq!(from_au(&note), None, "note mappings aren't Nova's");
        let registered = MidiMapping {
            channel: None,
            controller: MidiController::Registered { bank: 0, index: 5 },
            param_id: 11,
        };
        assert_eq!(to_au(registered), None, "AU has no MIDI 2.0 controllers");
    }
}
