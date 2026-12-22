//! MIDI controllers mapped to parameters: plugin.toml's `[[midi_map]]` defaults, and
//! controllers users teach (`[midi] learn`), saved with the session.
//!
//! One table answers every format. CLAP and AU hosts send the MIDI, and the processor turns
//! a mapped controller into the parameter's value (and tells the host, as an edit would);
//! VST3 hosts are told the mapping (`IMidiMapping`) and send the parameter themselves. A
//! learn waits for the next controller from either: the host's live controller (VST3
//! `IMidiLearn`) or one arriving in the audio.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use nova_plugin_api::MidiController;

/// A controller mapped to a parameter (plugin.toml `[[midi_map]]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiMapEntry {
    /// The parameter's index in [`PluginInfo::params`](crate::PluginInfo::params).
    pub param: usize,
    /// 0..=15; `None` for every channel.
    pub channel: Option<u8>,
    /// A control change, pitch bend or channel pressure (program changes and poly pressure
    /// don't map to parameters).
    pub controller: MidiController,
}

/// Controllers per channel: CC 0..=127, channel pressure, pitch bend.
const CONTROLLERS: usize = 130;
const ANY_CHANNEL: usize = 16;
/// No parameter (slots hold the parameter index + 1).
const NONE: u32 = 0;

fn controller_of(column: usize) -> MidiController {
    match column {
        128 => MidiController::ChannelPressure,
        129 => MidiController::PitchBend,
        number => MidiController::Cc(number as u8),
    }
}

/// The mapping table. Lock-free: the audio thread reads it and completes a learn; the main
/// thread changes it.
pub(crate) struct MidiMap {
    slots: Box<[AtomicU32]>,
    /// The parameter waiting for a controller, + 1.
    learning: AtomicU32,
    /// The table changed outside the main thread (a learn in the audio): saved and
    /// announced on the main thread.
    changed: AtomicBool,
    #[cfg(not(target_family = "wasm"))]
    enabled: bool,
}

/// One learned or default assignment, for the editor and the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiAssignment {
    /// The parameter's index (`param_index::*`).
    pub param: usize,
    /// The MIDI channel (0..=15) it listens on; `None` for every channel.
    pub channel: Option<u8>,
    /// The controller that moves it: a CC, pitch bend or channel pressure.
    pub controller: MidiController,
}

impl MidiMap {
    /// The controller that moves `param`, if one does.
    pub(crate) fn assignment_of(&self, param: usize) -> Option<MidiAssignment> {
        self.assignments().into_iter().find(|a| a.param == param)
    }

    pub(crate) fn assignments(&self) -> Vec<MidiAssignment> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let param = slot.load(Ordering::Acquire);
                (param != NONE).then(|| MidiAssignment {
                    param: param as usize - 1,
                    channel: (index / CONTROLLERS != ANY_CHANNEL)
                        .then_some((index / CONTROLLERS) as u8),
                    controller: controller_of(index % CONTROLLERS),
                })
            })
            .collect()
    }

    /// Waits for the next controller to move `param` (`None` stops waiting).
    /// `[thread-safe]`
    pub(crate) fn learn(&self, param: Option<usize>) {
        let value = param.map_or(NONE, |param| param as u32 + 1);
        self.learning.store(value, Ordering::Release);
    }

    pub(crate) fn learning(&self) -> Option<usize> {
        let param = self.learning.load(Ordering::Acquire);
        (param != NONE).then(|| param as usize - 1)
    }

    /// `param` no longer follows any controller. `[thread-safe]`
    pub(crate) fn forget(&self, param: usize) {
        let value = param as u32 + 1;
        for slot in self.slots.iter() {
            let _ = slot.compare_exchange(value, NONE, Ordering::AcqRel, Ordering::Acquire);
        }
        self.changed.store(true, Ordering::Release);
    }
}

/// `"cc74"`, `"pitch-bend"` or `"channel-pressure"`, as plugin.toml names them.
pub fn controller_name(controller: MidiController) -> String {
    match controller {
        MidiController::Cc(number) => format!("cc{number}"),
        MidiController::PitchBend => "pitch-bend".into(),
        MidiController::ChannelPressure => "channel-pressure".into(),
        MidiController::ProgramChange => "program-change".into(),
        MidiController::PolyPressure => "poly-pressure".into(),
    }
}

#[cfg(not(target_family = "wasm"))]
pub(crate) use hosted::{controller_message, controller_packet};

/// What only a plugin in a host uses: building the table, the audio thread's lookups and
/// learns, and the session's copy. The web build never builds a table.
#[cfg(not(target_family = "wasm"))]
mod hosted {
    use serde_json::{Value, json};

    use super::*;

    /// Rows: channels 0..=15, then "every channel".
    const ROWS: usize = 17;

    fn column(controller: MidiController) -> Option<usize> {
        match controller {
            MidiController::Cc(number) if number < 128 => Some(usize::from(number)),
            MidiController::ChannelPressure => Some(128),
            MidiController::PitchBend => Some(129),
            _ => None,
        }
    }

    /// CC 120..=127 are channel mode messages (All Sound Off, Reset All Controllers, All
    /// Notes Off, ...), which hosts send on their own at transport stop: a learn waits for
    /// a control the user moves instead.
    fn is_channel_mode(controller: MidiController) -> bool {
        matches!(controller, MidiController::Cc(120..=127))
    }

    /// The controller in a MIDI 1.0 channel message, with its value normalised to 0..=1.
    pub(crate) fn controller_message(data: [u8; 3]) -> Option<(u8, MidiController, f64)> {
        let channel = data[0] & 0x0f;
        match data[0] & 0xf0 {
            0xb0 if data[1] < 128 => Some((
                channel,
                MidiController::Cc(data[1]),
                f64::from(data[2] & 0x7f) / 127.0,
            )),
            0xd0 => Some((
                channel,
                MidiController::ChannelPressure,
                f64::from(data[1] & 0x7f) / 127.0,
            )),
            0xe0 => {
                let bend = u16::from(data[1] & 0x7f) | u16::from(data[2] & 0x7f) << 7;
                Some((
                    channel,
                    MidiController::PitchBend,
                    f64::from(bend) / 16383.0,
                ))
            }
            _ => None,
        }
    }

    /// The controller in a MIDI 2.0 channel voice packet, its 32-bit value normalised.
    pub(crate) fn controller_packet(words: [u32; 4]) -> Option<(u8, MidiController, f64)> {
        if words[0] >> 28 != 0x4 {
            return None;
        }
        let channel = ((words[0] >> 16) & 0x0f) as u8;
        let value = f64::from(words[1]) / f64::from(u32::MAX);
        match (words[0] >> 20) & 0x0f {
            0xb => Some((
                channel,
                MidiController::Cc(((words[0] >> 8) & 0x7f) as u8),
                value,
            )),
            0xd => Some((channel, MidiController::ChannelPressure, value)),
            0xe => Some((channel, MidiController::PitchBend, value)),
            _ => None,
        }
    }

    fn parse_controller(text: &str) -> Option<MidiController> {
        match text {
            "pitch-bend" => Some(MidiController::PitchBend),
            "channel-pressure" => Some(MidiController::ChannelPressure),
            cc => cc
                .strip_prefix("cc")?
                .parse::<u8>()
                .ok()
                .filter(|number| *number < 128)
                .map(MidiController::Cc),
        }
    }

    impl MidiMap {
        /// `[non-realtime]` The defaults; `learn` lets users change them.
        pub(crate) fn new(defaults: &[MidiMapEntry], learn: bool) -> Self {
            let map = Self {
                slots: (0..ROWS * CONTROLLERS)
                    .map(|_| AtomicU32::new(NONE))
                    .collect(),
                learning: AtomicU32::new(NONE),
                changed: AtomicBool::new(false),
                enabled: learn || !defaults.is_empty(),
            };
            map.reset(defaults);
            map
        }

        /// Whether the plugin maps controllers at all.
        pub(crate) fn is_enabled(&self) -> bool {
            self.enabled
        }

        fn slot(&self, channel: Option<u8>, controller: MidiController) -> Option<&AtomicU32> {
            let row = channel.map_or(ANY_CHANNEL, |channel| usize::from(channel.min(15)));
            Some(&self.slots[row * CONTROLLERS + column(controller)?])
        }

        /// Back to `defaults` (a session without learned controllers).
        pub(crate) fn reset(&self, defaults: &[MidiMapEntry]) {
            for slot in self.slots.iter() {
                slot.store(NONE, Ordering::Release);
            }
            for entry in defaults {
                if let Some(slot) = self.slot(entry.channel, entry.controller) {
                    slot.store(entry.param as u32 + 1, Ordering::Release);
                }
            }
        }

        /// The parameter `controller` on `channel` moves: a mapping for that channel first,
        /// then one for every channel. `[realtime-safe]`
        pub(crate) fn param_for(&self, channel: u8, controller: MidiController) -> Option<usize> {
            [Some(channel), None].into_iter().find_map(|channel| {
                let param = self.slot(channel, controller)?.load(Ordering::Acquire);
                (param != NONE).then(|| param as usize - 1)
            })
        }

        /// Completes a learn: `controller` on `channel` moves the waiting parameter from now
        /// on, in place of whatever it moved before, and the parameter stops following any
        /// other controller. False when nothing waited, and for a channel mode message,
        /// which leaves the learn waiting. `[realtime-safe]`
        pub(crate) fn take_learn(&self, channel: u8, controller: MidiController) -> bool {
            if is_channel_mode(controller) {
                return false;
            }
            let Some(slot) = self.slot(Some(channel), controller) else {
                return false;
            };
            let param = self.learning.swap(NONE, Ordering::AcqRel);
            if param == NONE {
                return false;
            }
            for other in self.slots.iter() {
                let _ = other.compare_exchange(param, NONE, Ordering::AcqRel, Ordering::Acquire);
            }
            slot.store(param, Ordering::Release);
            self.changed.store(true, Ordering::Release);
            true
        }

        /// `controller` on `channel` (`None`: every channel) moves `param` from now on, as a
        /// host asks (AU's parameter MIDI mappings). False for a controller that can't map.
        /// `[thread-safe]`
        pub(crate) fn assign(
            &self,
            channel: Option<u8>,
            controller: MidiController,
            param: usize,
        ) -> bool {
            let Some(slot) = self.slot(channel, controller) else {
                return false;
            };
            slot.store(param as u32 + 1, Ordering::Release);
            self.changed.store(true, Ordering::Release);
            true
        }

        /// Removes the mapping of `controller` on exactly `channel` (`None`: the one for
        /// every channel) if it moves `param`. False, changing nothing, when that slot
        /// holds anything else: a channel's own mapping and the every-channel one are
        /// separate. `[thread-safe]`
        pub(crate) fn unassign(
            &self,
            channel: Option<u8>,
            controller: MidiController,
            param: usize,
        ) -> bool {
            let removed = self.slot(channel, controller).is_some_and(|slot| {
                slot.compare_exchange(param as u32 + 1, NONE, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            });
            if removed {
                self.changed.store(true, Ordering::Release);
            }
            removed
        }

        /// True once after the table changed.
        pub(crate) fn take_changed(&self) -> bool {
            self.changed.swap(false, Ordering::AcqRel)
        }

        /// The table for the session, by parameter ID so it survives parameters being added:
        /// `[{ "param": id, "channel": n|null, "controller": "cc74" }]`.
        pub(crate) fn to_json(&self, param_id: impl Fn(usize) -> Option<u32>) -> Value {
            Value::Array(
                self.assignments()
                    .into_iter()
                    .filter_map(|a| {
                        Some(json!({
                            "param": param_id(a.param)?,
                            "channel": a.channel,
                            "controller": controller_name(a.controller),
                        }))
                    })
                    .collect(),
            )
        }

        /// Loads a table [`to_json`](Self::to_json) wrote, skipping entries for parameters
        /// that are gone. Anything but an array leaves `defaults`.
        pub(crate) fn load_json(
            &self,
            value: &Value,
            defaults: &[MidiMapEntry],
            index_of: impl Fn(u32) -> Option<usize>,
        ) {
            let Some(entries) = value.as_array() else {
                self.reset(defaults);
                return;
            };
            self.reset(&[]);
            for entry in entries {
                let param = entry["param"]
                    .as_u64()
                    .and_then(|id| u32::try_from(id).ok())
                    .and_then(&index_of);
                let channel = match &entry["channel"] {
                    Value::Null => Some(None),
                    channel => channel
                        .as_u64()
                        .filter(|channel| *channel < 16)
                        .map(|channel| Some(channel as u8)),
                };
                let controller = entry["controller"].as_str().and_then(parse_controller);
                if let (Some(param), Some(channel), Some(controller)) = (param, channel, controller)
                    && let Some(slot) = self.slot(channel, controller)
                {
                    slot.store(param as u32 + 1, Ordering::Release);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULTS: [MidiMapEntry; 2] = [
        MidiMapEntry {
            param: 0,
            channel: None,
            controller: MidiController::Cc(74),
        },
        MidiMapEntry {
            param: 1,
            channel: Some(9),
            controller: MidiController::PitchBend,
        },
    ];

    #[test]
    fn a_channels_own_mapping_comes_before_every_channels() {
        let map = MidiMap::new(&DEFAULTS, true);
        assert_eq!(map.param_for(3, MidiController::Cc(74)), Some(0));
        assert_eq!(map.param_for(9, MidiController::PitchBend), Some(1));
        assert_eq!(map.param_for(8, MidiController::PitchBend), None);
        map.learn(Some(2));
        assert!(map.take_learn(3, MidiController::Cc(74)));
        assert_eq!(map.param_for(3, MidiController::Cc(74)), Some(2));
        assert_eq!(map.param_for(4, MidiController::Cc(74)), Some(0));
        assert!(map.take_changed());
        assert!(!map.take_changed());
    }

    #[test]
    fn a_learn_moves_a_parameter_off_its_old_controller() {
        let map = MidiMap::new(&DEFAULTS, true);
        assert!(!map.take_learn(0, MidiController::Cc(1)), "nothing waits");
        map.learn(Some(0));
        assert_eq!(map.learning(), Some(0));
        assert!(map.take_learn(0, MidiController::Cc(1)));
        assert_eq!(map.param_for(5, MidiController::Cc(74)), None);
        assert_eq!(
            map.assignment_of(0),
            Some(MidiAssignment {
                param: 0,
                channel: Some(0),
                controller: MidiController::Cc(1),
            })
        );
        map.forget(0);
        assert_eq!(map.assignment_of(0), None);
        assert!(
            !map.take_learn(0, MidiController::ProgramChange),
            "not a mappable controller"
        );
    }

    #[test]
    fn unassigning_removes_exactly_the_named_mapping() {
        let map = MidiMap::new(&[], true);
        let cc = MidiController::Cc(74);
        assert!(map.assign(None, cc, 0));
        assert!(map.assign(Some(1), cc, 1));
        // Neither a mapping that isn't there nor another parameter's is removed.
        assert!(!map.unassign(Some(2), cc, 0));
        assert!(!map.unassign(Some(1), cc, 0));
        assert_eq!(
            (map.param_for(1, cc), map.param_for(2, cc)),
            (Some(1), Some(0))
        );
        // The every-channel mapping goes while channel 1 keeps its own.
        assert!(map.unassign(None, cc, 0));
        assert_eq!(
            (map.param_for(1, cc), map.param_for(2, cc)),
            (Some(1), None)
        );
        assert!(map.unassign(Some(1), cc, 1));
        assert_eq!(map.param_for(1, cc), None);
    }

    #[test]
    fn a_learn_waits_through_channel_mode_messages() {
        let map = MidiMap::new(&[], true);
        map.learn(Some(0));
        // What a host sends at transport stop: All Sound Off, Reset All Controllers, All
        // Notes Off.
        for number in [120, 121, 123, 127] {
            assert!(!map.take_learn(0, MidiController::Cc(number)));
        }
        assert_eq!(map.learning(), Some(0));
        assert!(map.take_learn(0, MidiController::Cc(119)));
        assert_eq!(map.param_for(0, MidiController::Cc(119)), Some(0));
    }

    #[test]
    fn the_session_table_round_trips_by_parameter_id() {
        let map = MidiMap::new(&DEFAULTS, true);
        map.learn(Some(2));
        map.take_learn(0, MidiController::ChannelPressure);
        let ids = [100, 200, 300];
        let json = map.to_json(|index| ids.get(index).copied());
        let other = MidiMap::new(&DEFAULTS, true);
        other.load_json(&json, &DEFAULTS, |id| {
            ids.iter().position(|&known| known == id)
        });
        assert_eq!(other.assignments(), map.assignments());
        // Without a saved table, the defaults.
        other.load_json(&serde_json::Value::Null, &DEFAULTS, |_| None);
        assert_eq!(other.param_for(0, MidiController::Cc(74)), Some(0));
    }

    #[test]
    fn controller_messages_read_their_values() {
        assert_eq!(
            controller_message([0xb2, 74, 127]),
            Some((2, MidiController::Cc(74), 1.0))
        );
        assert_eq!(
            controller_message([0xe0, 0x7f, 0x7f]),
            Some((0, MidiController::PitchBend, 1.0))
        );
        assert_eq!(controller_message([0x90, 60, 100]), None);
        let packet = [0x40b3_4a00, u32::MAX, 0, 0];
        assert_eq!(
            controller_packet(packet),
            Some((3, MidiController::Cc(74), 1.0))
        );
    }
}
