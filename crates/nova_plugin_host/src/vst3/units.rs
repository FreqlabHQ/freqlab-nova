//! Units (VST3's parameter groups, and the owners of program lists), program lists, the
//! names their programs give keys, and which parameter a MIDI program change on a channel
//! selects through.

use super::*;

/// A unit of a VST3 plugin (IUnitInfo): a group of parameters, possibly with a program
/// list of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3Unit {
    /// The unit's ID (0 for the root unit).
    pub id: i32,
    /// The parent unit's ID (the root unit, 0, has -1).
    pub parent: i32,
    /// The ID of the unit's program list, if it has one.
    pub program_list: Option<i32>,
    /// Display name.
    pub name: String,
}

/// A program list of a VST3 plugin: the root unit's (presets, as Nova's builds list them)
/// or another unit's (clap-wrapper's builds give each MIDI channel one for program
/// changes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3ProgramList {
    /// The list's ID, as [`Vst3Unit::program_list`] names it.
    pub id: i32,
    /// Display name.
    pub name: String,
    /// Program names, by index.
    pub programs: Vec<String>,
}

impl Vst3Instance {
    /// Every unit (IUnitInfo), root first as the plugin lists them.
    pub fn units(&self) -> Vec<Vst3Unit> {
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_unit_count(self.raw()) };
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the shim to fill.
                let mut unit: NovaVst3Unit = unsafe { std::mem::zeroed() };
                // SAFETY: a live plugin on the main thread; `unit` is a local the shim fills during
                // the call.
                unsafe { nova_vst3_unit_info(self.raw(), index, &mut unit) }.then(|| Vst3Unit {
                    id: unit.id,
                    parent: unit.parent,
                    program_list: (unit.program_list != NO_PROGRAM_LIST)
                        .then_some(unit.program_list),
                    name: fixed_utf16(&unit.name),
                })
            })
            .collect()
    }

    /// Every program list with its programs' names.
    pub fn program_lists(&self) -> Vec<Vst3ProgramList> {
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_program_list_count(self.raw()) };
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the shim to fill.
                let mut list: NovaVst3ProgramList = unsafe { std::mem::zeroed() };
                // SAFETY: a live plugin on the main thread; `list` is a local the shim fills during
                // the call.
                if !unsafe { nova_vst3_program_list_info(self.raw(), index, &mut list) } {
                    return None;
                }
                Some(Vst3ProgramList {
                    id: list.id,
                    name: fixed_utf16(&list.name),
                    programs: self.program_names(list.id, list.count.max(0)),
                })
            })
            .collect()
    }

    pub(super) fn program_names(&self, list: i32, count: i32) -> Vec<String> {
        (0..count)
            .filter_map(|index| {
                let mut name: ffi::Text = [0; 128];
                // SAFETY: a live plugin on the main thread; `name` is a local the shim
                // fills during the call.
                unsafe { nova_vst3_program_name(self.raw(), list, index, &mut name) }
                    .then(|| fixed_utf16(&name))
            })
            .collect()
    }

    /// Selects a program of any program list through its program-change parameter (the
    /// parameter VST3 gives the list's ID).
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] if there is no such list, or `index` is past its
    ///   last program.
    /// - [`HostError::Unsupported`] if the list has no program-change parameter.
    /// - As [`set_param`](Self::set_param) for that parameter.
    pub fn select_program_in(&mut self, list: i32, index: usize) -> Result<(), HostError> {
        let lists = self.program_lists();
        let count = lists
            .iter()
            .find(|candidate| candidate.id == list)
            .ok_or_else(|| HostError::InvalidArgument(format!("no program list {list}")))?
            .programs
            .len();
        if index >= count {
            return Err(HostError::InvalidArgument(format!("no program {index}")));
        }
        self.set_program_param(list, index)
    }

    /// Sets a program list's program-change parameter to program `index`.
    pub(super) fn set_program_param(&mut self, list: i32, index: usize) -> Result<(), HostError> {
        let (id, steps) = self
            .program_param(list)
            .ok_or(HostError::Unsupported("a program-change parameter"))?;
        let value = if steps > 0 {
            index as f64 / steps as f64
        } else {
            0.0
        };
        self.set_param(id, value)
    }

    /// The program-change parameter of a program list, and its step count.
    pub(super) fn program_param(&self, list: i32) -> Option<(u32, i32)> {
        let (mut id, mut steps) = (0, 0);
        // SAFETY: a live plugin.
        unsafe { nova_vst3_program_param(self.raw(), list, &mut id, &mut steps) }
            .then_some((id, steps))
    }

    /// Unit names as parameter groups: "Parent/Child", the root unit left out.
    pub(super) fn unit_paths(&self) -> Vec<(i32, String)> {
        let units = self.units();
        units
            .iter()
            .filter(|unit| unit.id != ROOT_UNIT)
            .map(|unit| {
                let mut names = vec![unit.name.clone()];
                let mut parent = unit.parent;
                // Bounded, in case a plugin's units loop.
                for _ in 0..units.len() {
                    match units.iter().find(|u| u.id == parent && u.id != ROOT_UNIT) {
                        Some(up) => {
                            names.push(up.name.clone());
                            parent = up.parent;
                        }
                        None => break,
                    }
                }
                names.reverse();
                (unit.id, names.join("/"))
            })
            .collect()
    }

    /// The parameter a MIDI program change on `channel` of event input `bus` selects
    /// through, and its step count: the one IMidiMapping names for `kCtrlProgramChange`,
    /// else the program-change parameter of the program list of the unit that channel
    /// plays (IUnitInfo::getUnitByBus), as the VST3 SDK describes program changes.
    pub fn program_change_param(&self, bus: u32, channel: u8) -> Option<(u32, i32)> {
        self.program_change_param_among(&self.units(), bus, channel)
    }

    /// As [`program_change_param`](Self::program_change_param), with the units already
    /// read.
    pub(super) fn program_change_param_among(
        &self,
        units: &[Vst3Unit],
        bus: u32,
        channel: u8,
    ) -> Option<(u32, i32)> {
        if let Some(id) = self.midi_mapping_on(bus, channel, PROGRAM_CHANGE) {
            let steps = self.step_count(id).unwrap_or(127);
            return Some((id, steps));
        }
        let mut unit = 0;
        // SAFETY: a live plugin.
        if !unsafe { nova_vst3_unit_by_bus(self.raw(), bus as i32, i32::from(channel), &mut unit) }
        {
            return None;
        }
        let list = units.iter().find(|u| u.id == unit)?.program_list?;
        self.program_param(list)
    }

    /// The plugin's names for keys (a drum map): what the current program of the program
    /// list each MIDI channel of the first event input plays gives them
    /// (`IUnitInfo::getProgramPitchName`). A channel plays its unit's list when that list
    /// names keys (`getUnitByBus`), else the root unit's. Names every channel shares come
    /// once, for every channel (-1); otherwise each channel's come with its channel.
    /// [`HostRequest::NoteNamesChanged`] means they changed.
    pub fn note_names(&self) -> Vec<crate::NoteName> {
        let units = self.units();
        let list_of = |unit: i32| units.iter().find(|u| u.id == unit)?.program_list;
        let root = list_of(ROOT_UNIT);
        // The (list, program) each channel reads its names from.
        let sources: Vec<Option<(i32, i32)>> = (0..16)
            .map(|channel| {
                let mut unit = 0;
                // SAFETY: a live plugin; `unit` is a local the shim writes during the call.
                let own = unsafe { nova_vst3_unit_by_bus(self.raw(), 0, channel, &mut unit) }
                    .then(|| list_of(unit))
                    .flatten();
                [own, root].into_iter().flatten().find_map(|list| {
                    let program = self.current_program(list);
                    // SAFETY: a live plugin.
                    unsafe { nova_vst3_has_pitch_names(self.raw(), list, program) }
                        .then_some((list, program))
                })
            })
            .collect();
        let names_of = |(list, program): (i32, i32), channel: i16| {
            (0..128_i16).filter_map(move |key| {
                let mut name: ffi::Text = [0; 128];
                // SAFETY: a live plugin on the main thread; `name` is a local the shim
                // fills during the call.
                unsafe { nova_vst3_pitch_name(self.raw(), list, program, key, &mut name) }.then(
                    || crate::NoteName {
                        name: fixed_utf16(&name),
                        port: 0,
                        key,
                        channel,
                    },
                )
            })
        };
        if sources.iter().all(|source| *source == sources[0]) {
            return sources[0]
                .map(|source| names_of(source, -1).collect())
                .unwrap_or_default();
        }
        sources
            .iter()
            .zip(0..)
            .filter_map(|(source, channel)| source.map(|source| names_of(source, channel)))
            .flatten()
            .collect()
    }

    /// The program list `list` has selected, from its program-change parameter; 0 when
    /// it has none.
    fn current_program(&self, list: i32) -> i32 {
        self.program_param(list).map_or(0, |(id, steps)| {
            (self.param_value(id) * f64::from(steps.max(0))).round() as i32
        })
    }

    fn step_count(&self, id: u32) -> Option<i32> {
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_param_count(self.raw()) };
        (0..count).find_map(|index| {
            // SAFETY: plain data for the shim to fill.
            let mut info: NovaVst3ParamInfo = unsafe { std::mem::zeroed() };
            // SAFETY: a live plugin on the main thread; `info` is a local the shim fills during the
            // call.
            (unsafe { nova_vst3_param_info(self.raw(), index, &mut info) } && info.id == id)
                .then_some(info.step_count)
        })
    }
}
