//! `IUnitInfo`: units, program lists and the names of keys.

use std::ffi::c_char;
use std::sync::atomic::Ordering;

use nova_plugin_api::CurrentNoteName;

use vst3::Steinberg::Vst::{
    BusDirection, IUnitInfoTrait, MediaType, ProgramListID, ProgramListInfo, String128, UnitID,
    UnitInfo,
};
use vst3::Steinberg::{
    IBStream, int16, int32, kInvalidArgument, kResultFalse, kResultOk, kResultTrue, tresult,
};

use super::ControllerObject;
use crate::guard;
use crate::text::copy_utf16;

impl<const O: u8> ControllerObject<O> {
    /// The key names program list `list` shows (plugin.toml `note_name`, or the names the
    /// plugin works out from its state), best first, from port 0, the event bus the program
    /// lists belong to. A MIDI channel's program-change list shows the names for that
    /// channel or for every channel; any other list (or none) shows every name, those for
    /// every channel first.
    fn pitch_names(&self, list: ProgramListID) -> Vec<CurrentNoteName> {
        let Some(names) = self.instance().and_then(|instance| {
            instance
                .caps
                .note_name
                .as_ref()
                .map(|names| names.current_names())
        }) else {
            return Vec::new();
        };
        let channel = self
            .table()
            .and_then(|table| table.midi_channel_of_list(list))
            .map(i16::from);
        let mut names: Vec<CurrentNoteName> = names
            .into_iter()
            .filter(|name| (0..128).contains(&name.key) && (name.port == -1 || name.port == 0))
            .filter(|name| {
                channel.is_none_or(|channel| name.channel == -1 || name.channel == channel)
            })
            .collect();
        if channel.is_none() {
            // Stable: within each group the plugin's order stays.
            names.sort_by_key(|name| name.channel != -1);
        }
        names
    }
}

impl<const O: u8> IUnitInfoTrait for ControllerObject<O> {
    unsafe fn getUnitCount(&self) -> int32 {
        guard("vst3 IUnitInfo::getUnitCount", 0, || {
            self.table().map_or(1, |table| table.units().len() as int32)
        })
    }

    unsafe fn getUnitInfo(&self, index: int32, info: *mut UnitInfo) -> tresult {
        guard("vst3 IUnitInfo::getUnitInfo", kResultFalse, || {
            let Some(table) = self.table() else {
                return kResultFalse;
            };
            let (Some(unit), Some(info)) = (
                usize::try_from(index)
                    .ok()
                    .and_then(|index| table.units().get(index)),
                // SAFETY: the host's out-parameter.
                unsafe { info.as_mut() },
            ) else {
                return kResultFalse;
            };
            info.id = unit.id;
            info.parentUnitId = unit.parent;
            info.programListId = unit.program_list;
            copy_utf16(&unit.name, &mut info.name);
            kResultTrue
        })
    }

    unsafe fn getProgramListCount(&self) -> int32 {
        guard("vst3 IUnitInfo::getProgramListCount", 0, || {
            self.table()
                .map_or(0, |table| table.program_lists().len() as int32)
        })
    }

    unsafe fn getProgramListInfo(&self, index: int32, info: *mut ProgramListInfo) -> tresult {
        guard("vst3 IUnitInfo::getProgramListInfo", kResultFalse, || {
            let Some(table) = self.table() else {
                return kResultFalse;
            };
            let (Some(list), Some(info)) = (
                usize::try_from(index)
                    .ok()
                    .and_then(|index| table.program_lists().get(index)),
                // SAFETY: the host's out-parameter.
                unsafe { info.as_mut() },
            ) else {
                return kResultFalse;
            };
            info.id = list.id();
            info.programCount = list.count();
            copy_utf16(list.name(), &mut info.name);
            kResultOk
        })
    }

    unsafe fn getProgramName(
        &self,
        list: ProgramListID,
        index: int32,
        name: *mut String128,
    ) -> tresult {
        guard("vst3 IUnitInfo::getProgramName", kResultFalse, || {
            let Some(table) = self.table() else {
                return kResultFalse;
            };
            let (Some(program), Some(name)) = (
                table
                    .program_list(list)
                    .and_then(|list| list.program_name(index)),
                // SAFETY: the host's out-parameter.
                unsafe { name.as_mut() },
            ) else {
                return kResultFalse;
            };
            copy_utf16(&program, name);
            kResultOk
        })
    }

    unsafe fn getProgramInfo(
        &self,
        _list: ProgramListID,
        _index: int32,
        _attribute: *const c_char,
        _value: *mut String128,
    ) -> tresult {
        guard("vst3 IUnitInfo::getProgramInfo", kResultFalse, || {
            kResultFalse
        })
    }

    unsafe fn hasProgramPitchNames(&self, list: ProgramListID, _index: int32) -> tresult {
        guard("vst3 IUnitInfo::hasProgramPitchNames", kResultFalse, || {
            // Names belong to keys, not programs.
            if self.pitch_names(list).is_empty() {
                kResultFalse
            } else {
                kResultTrue
            }
        })
    }

    unsafe fn getProgramPitchName(
        &self,
        list: ProgramListID,
        _index: int32,
        pitch: int16,
        name: *mut String128,
    ) -> tresult {
        guard("vst3 IUnitInfo::getProgramPitchName", kResultFalse, || {
            let names = self.pitch_names(list);
            let Some(found) = names.iter().find(|name| name.key == pitch) else {
                return kResultFalse;
            };
            // SAFETY: the host's out-parameter.
            let Some(name) = (unsafe { name.as_mut() }) else {
                return kInvalidArgument;
            };
            copy_utf16(&found.name, name);
            kResultTrue
        })
    }

    unsafe fn getSelectedUnit(&self) -> UnitID {
        guard("vst3 IUnitInfo::getSelectedUnit", 0, || {
            self.selected_unit.load(Ordering::Relaxed)
        })
    }

    unsafe fn selectUnit(&self, unit: UnitID) -> tresult {
        guard("vst3 IUnitInfo::selectUnit", kResultFalse, || {
            self.selected_unit.store(unit, Ordering::Relaxed);
            kResultTrue
        })
    }

    unsafe fn getUnitByBus(
        &self,
        media_type: MediaType,
        dir: BusDirection,
        bus: int32,
        channel: int32,
        unit: *mut UnitID,
    ) -> tresult {
        guard("vst3 IUnitInfo::getUnitByBus", kResultFalse, || {
            use vst3::Steinberg::Vst::BusDirections_::kInput;
            use vst3::Steinberg::Vst::MediaTypes_::kEvent;
            if media_type as u32 != kEvent as u32 || dir != kInput as BusDirection || bus != 0 {
                return kResultFalse;
            }
            let Some(found) = self.table().and_then(|table| {
                usize::try_from(channel)
                    .ok()
                    .and_then(|channel| table.midi_unit(channel))
            }) else {
                return kResultFalse;
            };
            if unit.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: the host's out-parameter.
            unsafe { *unit = found };
            kResultTrue
        })
    }

    unsafe fn setUnitProgramData(
        &self,
        _list: int32,
        _index: int32,
        _data: *mut IBStream,
    ) -> tresult {
        guard("vst3 IUnitInfo::setUnitProgramData", kResultFalse, || {
            kResultFalse
        })
    }
}
