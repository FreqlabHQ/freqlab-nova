//! MIDI controllers mapped to parameters: plugin.toml's `[[midi_map]]` defaults, and
//! controllers users teach (`[midi] learn`), saved with the session.
//!
//! One table answers every format. CLAP and AU hosts send the MIDI, and the processor turns
//! a mapped controller into the parameter's value (and tells the host, as an edit would);
//! VST3 hosts are told the mapping (`IMidiMapping`, `IMidiMapping2`) and send the parameter
//! themselves. A learn waits for the next controller from either: the host's live
//! controller (VST3 `IMidiLearn`, `IMidiLearn2`) or one arriving in the audio.
//!
//! MIDI 1.0 controllers have a slot each. MIDI 2.0 registered and assignable controllers
//! (16384 of each per channel) share a short list of [`MIDI2_MAPPINGS`] instead.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use nova_plugin_api::MidiController;

/// A controller mapped to a parameter (plugin.toml `[[midi_map]]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiMapEntry {
    /// The parameter's index in [`PluginInfo::params`](crate::PluginInfo::params).
    pub param: usize,
    /// 0..=15; `None` for every channel.
    pub channel: Option<u8>,
    /// A control change, pitch bend, channel pressure, or a MIDI 2.0 registered or
    /// assignable controller (program changes and poly pressure don't map to parameters).
    pub controller: MidiController,
}

/// Most MIDI 2.0 registered and assignable controllers one plugin maps at once.
#[cfg(not(target_family = "wasm"))]
pub(crate) const MIDI2_MAPPINGS: usize = 128;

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

/// The row and controller of a MIDI 2.0 list key (`hosted::midi2_key`).
fn midi2_of(key: u32) -> (usize, MidiController) {
    let (bank, index) = (((key >> 7) & 0x7f) as u8, (key & 0x7f) as u8);
    let controller = if key & 1 << 14 == 0 {
        MidiController::Registered { bank, index }
    } else {
        MidiController::Assignable { bank, index }
    };
    (((key >> 15) & 0x1f) as usize, controller)
}

/// The mapping table. Lock-free: the audio thread reads it and completes a learn; the main
/// thread changes it.
pub(crate) struct MidiMap {
    slots: Box<[AtomicU32]>,
    /// MIDI 2.0 controllers: a key (`hosted::midi2_key`) above the parameter + 1, 0 where
    /// free.
    midi2: Box<[AtomicU64]>,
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
    /// The controller that moves it: a CC, pitch bend, channel pressure, or a MIDI 2.0
    /// registered or assignable controller.
    pub controller: MidiController,
}

impl MidiMap {
    /// The controller that moves `param`, if one does.
    pub(crate) fn assignment_of(&self, param: usize) -> Option<MidiAssignment> {
        self.assignments().into_iter().find(|a| a.param == param)
    }

    pub(crate) fn assignments(&self) -> Vec<MidiAssignment> {
        let channel = |row: usize| (row != ANY_CHANNEL).then_some(row as u8);
        let midi1 = self.slots.iter().enumerate().filter_map(|(index, slot)| {
            let param = slot.load(Ordering::Acquire);
            (param != NONE).then(|| MidiAssignment {
                param: param as usize - 1,
                channel: channel(index / CONTROLLERS),
                controller: controller_of(index % CONTROLLERS),
            })
        });
        let midi2 = self.midi2.iter().filter_map(|entry| {
            let entry = entry.load(Ordering::Acquire);
            let (key, param) = ((entry >> 32) as u32, entry as u32);
            (param != NONE).then(|| {
                let (row, controller) = midi2_of(key);
                MidiAssignment {
                    param: param as usize - 1,
                    channel: channel(row),
                    controller,
                }
            })
        });
        midi1.chain(midi2).collect()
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
        self.release(param as u32 + 1, None);
        self.changed.store(true, Ordering::Release);
    }

    /// Frees every slot and list entry holding `value` (a parameter + 1), except the list
    /// entry for `keep`.
    fn release(&self, value: u32, keep: Option<u32>) {
        for slot in self.slots.iter() {
            let _ = slot.compare_exchange(value, NONE, Ordering::AcqRel, Ordering::Acquire);
        }
        for entry in self.midi2.iter() {
            let current = entry.load(Ordering::Acquire);
            if current as u32 == value && keep != Some((current >> 32) as u32) {
                let _ = entry.compare_exchange(current, 0, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }
}

/// `"cc74"`, `"pitch-bend"`, `"channel-pressure"`, or `"registered-0-5"` and
/// `"assignable-1-20"` (bank, then index), as plugin.toml names them.
pub fn controller_name(controller: MidiController) -> String {
    match controller {
        MidiController::Cc(number) => format!("cc{number}"),
        MidiController::PitchBend => "pitch-bend".into(),
        MidiController::ChannelPressure => "channel-pressure".into(),
        MidiController::ProgramChange => "program-change".into(),
        MidiController::PolyPressure => "poly-pressure".into(),
        MidiController::Registered { bank, index } => format!("registered-{bank}-{index}"),
        MidiController::Assignable { bank, index } => format!("assignable-{bank}-{index}"),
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

    /// A MIDI 2.0 controller on a row (a channel, or [`ANY_CHANNEL`]) as a list key: never 0,
    /// which marks a free entry.
    fn midi2_key(row: usize, controller: MidiController) -> Option<u32> {
        let (kind, bank, index) = match controller {
            MidiController::Registered { bank, index } => (0, bank, index),
            MidiController::Assignable { bank, index } => (1, bank, index),
            _ => return None,
        };
        (bank < 128 && index < 128).then(|| {
            1 << 20 | (row as u32) << 15 | kind << 14 | u32::from(bank) << 7 | u32::from(index)
        })
    }

    /// A list entry: the key above the parameter + 1.
    fn midi2_entry(key: u32, param: u32) -> u64 {
        u64::from(key) << 32 | u64::from(param)
    }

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

    /// The controller in a MIDI 2.0 channel voice packet, its 32-bit value normalised:
    /// control changes, registered and assignable controllers (absolute; relative ones
    /// are steps, not positions), pressure and pitch bend.
    pub(crate) fn controller_packet(words: [u32; 4]) -> Option<(u8, MidiController, f64)> {
        if words[0] >> 28 != 0x4 {
            return None;
        }
        let channel = ((words[0] >> 16) & 0x0f) as u8;
        let (bank, index) = (((words[0] >> 8) & 0x7f) as u8, (words[0] & 0x7f) as u8);
        let value = f64::from(words[1]) / f64::from(u32::MAX);
        match (words[0] >> 20) & 0x0f {
            0xb => Some((
                channel,
                MidiController::Cc(((words[0] >> 8) & 0x7f) as u8),
                value,
            )),
            0x2 => Some((channel, MidiController::Registered { bank, index }, value)),
            0x3 => Some((channel, MidiController::Assignable { bank, index }, value)),
            0xd => Some((channel, MidiController::ChannelPressure, value)),
            0xe => Some((channel, MidiController::PitchBend, value)),
            _ => None,
        }
    }

    fn parse_controller(text: &str) -> Option<MidiController> {
        let bank_index = |rest: &str| {
            let (bank, index) = rest.split_once('-')?;
            let seven_bit = |text: &str| text.parse::<u8>().ok().filter(|n| *n < 128);
            Some((seven_bit(bank)?, seven_bit(index)?))
        };
        if let Some(rest) = text.strip_prefix("registered-") {
            let (bank, index) = bank_index(rest)?;
            return Some(MidiController::Registered { bank, index });
        }
        if let Some(rest) = text.strip_prefix("assignable-") {
            let (bank, index) = bank_index(rest)?;
            return Some(MidiController::Assignable { bank, index });
        }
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
                midi2: (0..MIDI2_MAPPINGS).map(|_| AtomicU64::new(0)).collect(),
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

        fn row(channel: Option<u8>) -> usize {
            channel.map_or(ANY_CHANNEL, |channel| usize::from(channel.min(15)))
        }

        fn slot(&self, channel: Option<u8>, controller: MidiController) -> Option<&AtomicU32> {
            Some(&self.slots[Self::row(channel) * CONTROLLERS + column(controller)?])
        }

        /// The list entry for a MIDI 2.0 controller's key, if it has one.
        fn midi2_slot(&self, key: u32) -> Option<&AtomicU64> {
            self.midi2
                .iter()
                .find(|entry| (entry.load(Ordering::Acquire) >> 32) as u32 == key)
        }

        /// Whether a MIDI 2.0 controller's key has an entry or a free one to take.
        fn midi2_room(&self, key: u32) -> bool {
            self.midi2.iter().any(|entry| {
                let current = entry.load(Ordering::Acquire);
                current == 0 || (current >> 32) as u32 == key
            })
        }

        /// `controller` on `channel` moves `param` (+ 1). False for a controller that can't
        /// map, or a MIDI 2.0 one when [`MIDI2_MAPPINGS`] are taken.
        fn put(&self, channel: Option<u8>, controller: MidiController, value: u32) -> bool {
            if let Some(slot) = self.slot(channel, controller) {
                slot.store(value, Ordering::Release);
                return true;
            }
            let Some(key) = midi2_key(Self::row(channel), controller) else {
                return false;
            };
            let entry = midi2_entry(key, value);
            if let Some(current) = self.midi2_slot(key) {
                current.store(entry, Ordering::Release);
                return true;
            }
            self.midi2.iter().any(|free| {
                free.compare_exchange(0, entry, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            })
        }

        /// The parameter `controller` on exactly `channel` moves.
        fn lookup(&self, channel: Option<u8>, controller: MidiController) -> Option<usize> {
            let param = match self.slot(channel, controller) {
                Some(slot) => slot.load(Ordering::Acquire),
                None => {
                    let key = midi2_key(Self::row(channel), controller)?;
                    self.midi2_slot(key)?.load(Ordering::Acquire) as u32
                }
            };
            (param != NONE).then(|| param as usize - 1)
        }

        /// Back to `defaults` (a session without learned controllers).
        pub(crate) fn reset(&self, defaults: &[MidiMapEntry]) {
            for slot in self.slots.iter() {
                slot.store(NONE, Ordering::Release);
            }
            for entry in self.midi2.iter() {
                entry.store(0, Ordering::Release);
            }
            for entry in defaults {
                self.put(entry.channel, entry.controller, entry.param as u32 + 1);
            }
        }

        /// The parameter `controller` on `channel` moves: a mapping for that channel first,
        /// then one for every channel. `[realtime-safe]`
        pub(crate) fn param_for(&self, channel: u8, controller: MidiController) -> Option<usize> {
            [Some(channel), None]
                .into_iter()
                .find_map(|channel| self.lookup(channel, controller))
        }

        /// Completes a learn: `controller` on `channel` moves the waiting parameter from now
        /// on, in place of whatever it moved before, and the parameter stops following any
        /// other controller. False when nothing waited, and for a channel mode message or
        /// a MIDI 2.0 controller with every [`MIDI2_MAPPINGS`] taken, which leave the learn
        /// waiting. `[realtime-safe]`
        pub(crate) fn take_learn(&self, channel: u8, controller: MidiController) -> bool {
            if is_channel_mode(controller) || self.learning.load(Ordering::Acquire) == NONE {
                return false;
            }
            let midi2 = midi2_key(Self::row(Some(channel)), controller);
            let mappable = match midi2 {
                Some(key) => self.midi2_room(key),
                None => self.slot(Some(channel), controller).is_some(),
            };
            if !mappable {
                return false;
            }
            let param = self.learning.swap(NONE, Ordering::AcqRel);
            if param == NONE {
                return false;
            }
            self.release(param, midi2);
            self.put(Some(channel), controller, param);
            self.changed.store(true, Ordering::Release);
            true
        }

        /// `controller` on `channel` (`None`: every channel) moves `param` from now on, as a
        /// host asks (AU's parameter MIDI mappings). False for a controller that can't map,
        /// or a MIDI 2.0 one with every [`MIDI2_MAPPINGS`] taken. `[thread-safe]`
        pub(crate) fn assign(
            &self,
            channel: Option<u8>,
            controller: MidiController,
            param: usize,
        ) -> bool {
            let assigned = self.put(channel, controller, param as u32 + 1);
            if assigned {
                self.changed.store(true, Ordering::Release);
            }
            assigned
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
            let value = param as u32 + 1;
            let removed = match self.slot(channel, controller) {
                Some(slot) => slot
                    .compare_exchange(value, NONE, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok(),
                None => midi2_key(Self::row(channel), controller).is_some_and(|key| {
                    self.midi2_slot(key).is_some_and(|entry| {
                        entry
                            .compare_exchange(
                                midi2_entry(key, value),
                                0,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                    })
                }),
            };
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
                {
                    self.put(channel, controller, param as u32 + 1);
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
        // Registered controller 0:5 (portamento time) and assignable 1:20, on channel 2.
        assert_eq!(
            controller_packet([0x4022_0005, u32::MAX, 0, 0]),
            Some((2, REGISTERED, 1.0))
        );
        assert_eq!(
            controller_packet([0x4032_0114, 0, 0, 0]),
            Some((2, ASSIGNABLE, 0.0))
        );
        // Relative controllers are steps, not positions.
        assert_eq!(controller_packet([0x4042_0005, 1, 0, 0]), None);
    }

    const REGISTERED: MidiController = MidiController::Registered { bank: 0, index: 5 };
    const ASSIGNABLE: MidiController = MidiController::Assignable { bank: 1, index: 20 };

    #[test]
    fn midi_2_controllers_map_learn_and_round_trip_like_midi_1_ones() {
        let defaults = [MidiMapEntry {
            param: 0,
            channel: None,
            controller: REGISTERED,
        }];
        let map = MidiMap::new(&defaults, true);
        assert_eq!(map.param_for(4, REGISTERED), Some(0));
        assert_eq!(
            map.param_for(4, MidiController::Registered { bank: 0, index: 6 }),
            None
        );
        // A learn moves parameter 0 off its default onto channel 2's assignable controller.
        map.learn(Some(0));
        assert!(map.take_learn(2, ASSIGNABLE));
        assert_eq!(map.param_for(4, REGISTERED), None);
        assert_eq!(map.param_for(2, ASSIGNABLE), Some(0));
        assert_eq!(map.param_for(3, ASSIGNABLE), None);
        assert!(map.assign(Some(2), ASSIGNABLE, 1), "replaces channel 2's");
        assert_eq!(map.param_for(2, ASSIGNABLE), Some(1));
        assert!(map.assign(None, REGISTERED, 2));
        assert_eq!(
            map.assignments(),
            [
                MidiAssignment {
                    param: 1,
                    channel: Some(2),
                    controller: ASSIGNABLE,
                },
                MidiAssignment {
                    param: 2,
                    channel: None,
                    controller: REGISTERED,
                },
            ]
        );

        let ids = [100, 200, 300];
        let json = map.to_json(|index| ids.get(index).copied());
        assert_eq!(json[0]["controller"], "assignable-1-20");
        assert_eq!(json[1]["controller"], "registered-0-5");
        let other = MidiMap::new(&[], true);
        other.load_json(&json, &[], |id| ids.iter().position(|&known| known == id));
        assert_eq!(other.assignments(), map.assignments());

        assert!(!map.unassign(Some(2), ASSIGNABLE, 2), "another parameter's");
        assert!(map.unassign(Some(2), ASSIGNABLE, 1));
        map.forget(2);
        assert!(map.assignments().is_empty());
    }

    #[test]
    fn midi_2_mappings_stop_at_the_lists_length() {
        let map = MidiMap::new(&[], true);
        let controller = |n: usize| MidiController::Assignable {
            bank: (n / 128) as u8,
            index: (n % 128) as u8,
        };
        for n in 0..MIDI2_MAPPINGS {
            assert!(map.assign(None, controller(n), 0));
        }
        assert!(!map.assign(None, controller(MIDI2_MAPPINGS), 1), "full");
        assert!(
            map.assign(None, controller(0), 1),
            "a mapped one still moves"
        );
        map.learn(Some(2));
        assert!(!map.take_learn(0, controller(MIDI2_MAPPINGS)));
        assert_eq!(map.learning(), Some(2), "the learn still waits");
        assert!(map.take_learn(0, MidiController::Cc(1)));
        assert!(
            !map.assign(
                None,
                MidiController::Registered {
                    bank: 128,
                    index: 0
                },
                0
            ),
            "seven-bit banks only"
        );
    }
}
