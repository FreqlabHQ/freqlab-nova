//! `INoteExpressionController` and `INoteExpressionPhysicalUIMapping`: the six predefined
//! note expressions an MPE plugin takes, with the SDK's ranges, units and value text; and
//! `IKeyswitchController`, the instrument's articulation key switches.

use vst3::Steinberg::Vst::NoteExpressionTypeIDs_::{
    kBrightnessTypeID, kExpressionTypeID, kInvalidTypeID, kPanTypeID, kTuningTypeID,
    kVibratoTypeID, kVolumeTypeID,
};
use vst3::Steinberg::Vst::NoteExpressionTypeInfo_::NoteExpressionTypeFlags_::{
    kIsAbsolute, kIsBipolar,
};
use vst3::Steinberg::Vst::PhysicalUITypeIDs_::{kPUIXMovement, kPUIYMovement};
use vst3::Steinberg::Vst::{
    IKeyswitchControllerTrait, INoteExpressionControllerTrait,
    INoteExpressionPhysicalUIMappingTrait, KeyswitchInfo, NoteExpressionTypeID,
    NoteExpressionTypeInfo, NoteExpressionValue, PhysicalUIMapList, String128, TChar, kNoParamId,
};
use vst3::Steinberg::{
    int16, int32, kInvalidArgument, kResultFalse, kResultOk, kResultTrue, tresult,
};

use super::ControllerObject;
use crate::guard;
use crate::text::{copy_utf16, read_utf16};

/// How a type's normalised value reads.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Scale {
    /// `20 * log10(4 * value)` dB: 0.25 is 0 dB, 1 is +12 dB.
    Decibels,
    /// Left to right around a centre at 0.5.
    Pan,
    /// `240 * (value - 0.5)` semitones: ten octaves either way.
    Semitones,
    /// 0 to 100 %.
    Percent,
}

/// One predefined note expression type, as the SDK defines it (`ivstnoteexpression.h`).
#[derive(Debug)]
pub(crate) struct ExpressionType {
    pub(crate) id: u32,
    title: &'static str,
    short_title: &'static str,
    units: &'static str,
    default: f64,
    scale: Scale,
}

/// Every predefined type the core takes from VST3 (`convert::expression_from_vst3`), in
/// the SDK's order. Hosts offer a lane for each type listed.
pub(crate) static NOTE_EXPRESSIONS: [ExpressionType; 6] = [
    ExpressionType {
        id: kVolumeTypeID,
        title: "Volume",
        short_title: "Vol",
        units: "dB",
        default: 0.25,
        scale: Scale::Decibels,
    },
    ExpressionType {
        id: kPanTypeID,
        title: "Pan",
        short_title: "Pan",
        units: "",
        default: 0.5,
        scale: Scale::Pan,
    },
    ExpressionType {
        id: kTuningTypeID,
        title: "Tuning",
        short_title: "Tun",
        units: "st",
        default: 0.5,
        scale: Scale::Semitones,
    },
    ExpressionType {
        id: kVibratoTypeID,
        title: "Vibrato",
        short_title: "Vib",
        units: "%",
        default: 0.0,
        scale: Scale::Percent,
    },
    ExpressionType {
        id: kExpressionTypeID,
        title: "Expression",
        short_title: "Expr",
        units: "%",
        default: 0.0,
        scale: Scale::Percent,
    },
    ExpressionType {
        id: kBrightnessTypeID,
        title: "Brightness",
        short_title: "Brit",
        units: "%",
        default: 0.5,
        scale: Scale::Percent,
    },
];

impl ExpressionType {
    fn find(id: NoteExpressionTypeID) -> Option<&'static Self> {
        NOTE_EXPRESSIONS.iter().find(|ty| ty.id == id)
    }

    fn is_bipolar(&self) -> bool {
        matches!(self.scale, Scale::Pan | Scale::Semitones)
    }

    fn info(&self) -> NoteExpressionTypeInfo {
        // SAFETY: plain data.
        let mut info: NoteExpressionTypeInfo = unsafe { std::mem::zeroed() };
        info.typeId = self.id;
        copy_utf16(self.title, &mut info.title);
        copy_utf16(self.short_title, &mut info.shortTitle);
        copy_utf16(self.units, &mut info.units);
        info.unitId = -1;
        info.valueDesc.defaultValue = self.default;
        info.valueDesc.minimum = 0.0;
        info.valueDesc.maximum = 1.0;
        info.associatedParameterId = kNoParamId;
        // Events carry absolute values, never offsets from the note's current one.
        info.flags = kIsAbsolute as i32;
        if self.is_bipolar() {
            info.flags |= kIsBipolar as i32;
        }
        info
    }

    /// The value as hosts show it beside the units (the SDK prints the plain number).
    pub(crate) fn text(&self, value: f64) -> String {
        let value = value.clamp(0.0, 1.0);
        match self.scale {
            Scale::Decibels if value <= 0.0 => "-inf".into(),
            Scale::Decibels => format!("{:.1}", 20.0 * (4.0 * value).log10()),
            Scale::Pan => {
                let pan = ((value - 0.5) * 200.0).round() as i32;
                match pan {
                    0 => "C".into(),
                    pan if pan < 0 => format!("L{}", -pan),
                    pan => format!("R{pan}"),
                }
            }
            Scale::Semitones => format!("{:+.2}", 240.0 * (value - 0.5)),
            Scale::Percent => format!("{:.1}", value * 100.0),
        }
    }

    /// The normalised value for `text` as [`text`](Self::text) writes it, with or without the
    /// units; `None` outside the range.
    pub(crate) fn parse(&self, text: &str) -> Option<f64> {
        let text = text.trim();
        let number = |text: &str| {
            text.trim_end_matches(self.units)
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
        };
        let value = match self.scale {
            Scale::Decibels if text.eq_ignore_ascii_case("-inf") => 0.0,
            Scale::Decibels => 10f64.powf(number(text)? / 20.0) / 4.0,
            Scale::Pan => {
                let upper = text.to_ascii_uppercase();
                let pan = if upper == "C" {
                    0.0
                } else if let Some(rest) = upper.strip_prefix('L') {
                    -number(rest)?
                } else if let Some(rest) = upper.strip_prefix('R') {
                    number(rest)?
                } else {
                    number(text)?
                };
                pan / 200.0 + 0.5
            }
            Scale::Semitones => number(text)? / 240.0 + 0.5,
            Scale::Percent => number(text)? / 100.0,
        };
        (0.0..=1.0 + 1e-9)
            .contains(&value)
            .then_some(value.min(1.0))
    }
}

impl<const O: u8> ControllerObject<O> {
    /// The expressions listed for an event input bus and channel: every type for an MPE
    /// plugin's buses, on every channel (MPE spreads notes over them).
    fn expressions(&self, bus: int32, channel: int16) -> &'static [ExpressionType] {
        let listed = self.table().is_some_and(|table| table.mpe())
            && (0..16).contains(&channel)
            && self
                .instance()
                .is_some_and(|instance| (0..instance.event_input_count() as int32).contains(&bus));
        if listed { &NOTE_EXPRESSIONS } else { &[] }
    }
}

impl<const O: u8> INoteExpressionControllerTrait for ControllerObject<O> {
    unsafe fn getNoteExpressionCount(&self, bus: int32, channel: int16) -> int32 {
        guard(
            "vst3 INoteExpressionController::getNoteExpressionCount",
            0,
            || self.expressions(bus, channel).len() as int32,
        )
    }

    unsafe fn getNoteExpressionInfo(
        &self,
        bus: int32,
        channel: int16,
        index: int32,
        info: *mut NoteExpressionTypeInfo,
    ) -> tresult {
        guard(
            "vst3 INoteExpressionController::getNoteExpressionInfo",
            kResultFalse,
            || {
                let expressions = self.expressions(bus, channel);
                let (Some(expression), Some(info)) = (
                    usize::try_from(index)
                        .ok()
                        .and_then(|index| expressions.get(index)),
                    // SAFETY: the host's out-parameter.
                    unsafe { info.as_mut() },
                ) else {
                    return kResultFalse;
                };
                *info = expression.info();
                kResultOk
            },
        )
    }

    unsafe fn getNoteExpressionStringByValue(
        &self,
        bus: int32,
        channel: int16,
        id: NoteExpressionTypeID,
        value: NoteExpressionValue,
        string: *mut String128,
    ) -> tresult {
        guard(
            "vst3 INoteExpressionController::getNoteExpressionStringByValue",
            kResultFalse,
            || {
                let Some(expression) =
                    ExpressionType::find(id).filter(|_| !self.expressions(bus, channel).is_empty())
                else {
                    return kResultFalse;
                };
                // SAFETY: the host's out-parameter.
                let Some(string) = (unsafe { string.as_mut() }) else {
                    return kInvalidArgument;
                };
                copy_utf16(&expression.text(value), string);
                kResultTrue
            },
        )
    }

    unsafe fn getNoteExpressionValueByString(
        &self,
        bus: int32,
        channel: int16,
        id: NoteExpressionTypeID,
        string: *const TChar,
        value: *mut NoteExpressionValue,
    ) -> tresult {
        guard(
            "vst3 INoteExpressionController::getNoteExpressionValueByString",
            kResultFalse,
            || {
                let Some(expression) =
                    ExpressionType::find(id).filter(|_| !self.expressions(bus, channel).is_empty())
                else {
                    return kResultFalse;
                };
                // SAFETY: the host's NUL-terminated string.
                let parsed =
                    unsafe { read_utf16(string, 128) }.and_then(|text| expression.parse(&text));
                match parsed {
                    Some(parsed) if !value.is_null() => {
                        // SAFETY: the host's out-parameter.
                        unsafe { *value = parsed };
                        kResultTrue
                    }
                    _ => kResultFalse,
                }
            },
        )
    }
}

impl<const O: u8> INoteExpressionPhysicalUIMappingTrait for ControllerObject<O> {
    unsafe fn getPhysicalUIMapping(
        &self,
        bus: int32,
        channel: int16,
        list: *mut PhysicalUIMapList,
    ) -> tresult {
        guard(
            "vst3 INoteExpressionPhysicalUIMapping::getPhysicalUIMapping",
            kResultFalse,
            || {
                // SAFETY: the host's list for the call.
                let Some(list) = (unsafe { list.as_mut() }) else {
                    return kInvalidArgument;
                };
                if self.expressions(bus, channel).is_empty() || list.map.is_null() {
                    return kResultFalse;
                }
                for index in 0..list.count as usize {
                    // SAFETY: the host's array of `count` entries.
                    let entry = unsafe { &mut *list.map.add(index) };
                    // Hosts with MPE controllers route X to tuning and Y to brightness, as
                    // other VST3 plugins map them. VST3 has no pressure expression: pressure
                    // arrives as poly pressure.
                    entry.noteExpressionTypeID = match entry.physicalUITypeID {
                        t if t == kPUIXMovement as u32 => kTuningTypeID,
                        t if t == kPUIYMovement as u32 => kBrightnessTypeID,
                        _ => kInvalidTypeID,
                    } as NoteExpressionTypeID;
                }
                kResultTrue
            },
        )
    }
}

impl<const O: u8> ControllerObject<O> {
    /// The key switches on the first event bus (on every channel): plugin.toml
    /// `[[keyswitch]]`.
    fn keyswitches(&self, bus: int32, channel: int16) -> &'static [nova_plugin_api::Keyswitch] {
        if bus != 0 || !(0..16).contains(&channel) {
            return &[];
        }
        self.instance()
            .and_then(|instance| instance.caps.keyswitches.as_ref().map(|k| k.keyswitches()))
            .unwrap_or(&[])
    }
}

impl<const O: u8> IKeyswitchControllerTrait for ControllerObject<O> {
    unsafe fn getKeyswitchCount(&self, bus: int32, channel: int16) -> int32 {
        guard("vst3 IKeyswitchController::getKeyswitchCount", 0, || {
            self.keyswitches(bus, channel).len() as int32
        })
    }

    unsafe fn getKeyswitchInfo(
        &self,
        bus: int32,
        channel: int16,
        index: int32,
        info: *mut KeyswitchInfo,
    ) -> tresult {
        guard(
            "vst3 IKeyswitchController::getKeyswitchInfo",
            kResultFalse,
            || {
                use vst3::Steinberg::Vst::KeyswitchTypeIDs_::{
                    kKeyRangeTypeID, kNoteOnKeyswitchTypeID,
                };
                let switches = self.keyswitches(bus, channel);
                let (Some(switch), Some(info)) = (
                    usize::try_from(index)
                        .ok()
                        .and_then(|index| switches.get(index)),
                    // SAFETY: the host's out-parameter.
                    unsafe { info.as_mut() },
                ) else {
                    return kResultFalse;
                };
                // SAFETY: plain data.
                *info = unsafe { std::mem::zeroed() };
                info.typeId = if switch.key_max > switch.key_min {
                    kKeyRangeTypeID
                } else {
                    kNoteOnKeyswitchTypeID
                };
                copy_utf16(switch.name, &mut info.title);
                copy_utf16(switch.short_name, &mut info.shortTitle);
                info.keyswitchMin = i32::from(switch.key_min);
                info.keyswitchMax = i32::from(switch.key_max);
                info.keyRemapped = -1;
                info.unitId = 0;
                kResultOk
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(id: u32) -> &'static ExpressionType {
        ExpressionType::find(id).unwrap()
    }

    #[test]
    fn every_type_has_the_sdks_default_and_bipolar_flag() {
        let volume = of(kVolumeTypeID).info();
        assert_eq!(volume.valueDesc.defaultValue, 0.25, "0 dB");
        assert_eq!(volume.flags & kIsBipolar as i32, 0);
        for id in [kPanTypeID, kTuningTypeID] {
            let info = of(id).info();
            assert_eq!(info.valueDesc.defaultValue, 0.5);
            assert_ne!(info.flags & kIsBipolar as i32, 0);
        }
        for ty in &NOTE_EXPRESSIONS {
            let info = ty.info();
            assert_ne!(info.flags & kIsAbsolute as i32, 0);
            assert_eq!(info.associatedParameterId, kNoParamId);
            assert_eq!(info.valueDesc.maximum, 1.0);
        }
    }

    #[test]
    fn values_read_in_real_units_and_parse_back() {
        assert_eq!(of(kVolumeTypeID).text(0.25), "0.0");
        assert_eq!(of(kVolumeTypeID).text(1.0), "12.0");
        assert_eq!(of(kVolumeTypeID).text(0.0), "-inf");
        assert_eq!(of(kTuningTypeID).text(0.5 + 2.0 / 240.0), "+2.00");
        assert_eq!(of(kPanTypeID).text(0.5), "C");
        assert_eq!(of(kPanTypeID).text(0.25), "L50");
        assert_eq!(of(kPanTypeID).text(1.0), "R100");
        assert_eq!(of(kBrightnessTypeID).text(0.5), "50.0");
        for ty in &NOTE_EXPRESSIONS {
            for value in [0.1, 0.25, 0.5, 0.75, 1.0] {
                let parsed = ty.parse(&ty.text(value)).unwrap();
                assert!(
                    (parsed - value).abs() < 0.01,
                    "{} {value} -> {parsed}",
                    ty.title
                );
            }
        }
        assert_eq!(of(kVolumeTypeID).parse("-inf"), Some(0.0));
        assert_eq!(of(kTuningTypeID).parse("-12 st"), Some(0.45));
        assert_eq!(of(kTuningTypeID).parse("+200"), None, "past ten octaves");
        assert_eq!(of(kVibratoTypeID).parse("abc"), None);
    }
}
