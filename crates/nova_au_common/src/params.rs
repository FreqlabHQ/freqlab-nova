//! The parameter table the unit answers from: AU parameter IDs (the plugin's own), their
//! info, flags, units and clumps as the wrapper builds reported them, and each value for a
//! realtime-safe `AudioUnitGetParameter`.

use std::sync::atomic::{AtomicU32, Ordering};

use nova_plugin_api::{CurrentRemoteControlsPage, DisplayCurve, ParamInfo, PluginParamsQuery};
use objc2_core_foundation::{CFRetained, CFString};
use parking_lot::Mutex;

use crate::sys::{AudioUnitParameterOptions, AudioUnitParameterUnit, PARAMETER_FLAG_GLOBAL};

/// One parameter as the unit reports it to hosts.
pub struct Param {
    /// The AU parameter ID: the plugin's own parameter ID.
    pub id: u32,
    /// The plugin's description of the parameter.
    pub info: ParamInfo,
    /// The name hosts show (`"Parameter"` when the plugin gives none).
    pub name: CFRetained<CFString>,
    /// The `AudioUnitParameterInfo` flags hosts read.
    pub flags: AudioUnitParameterOptions,
    /// The unit hosts label and scale the value with.
    pub unit: AudioUnitParameterUnit,
    /// 0 for none; otherwise `ParameterClumpName` names it.
    pub clump: u32,
    /// The value the host reads, an `f32` as AU parameters are.
    value: AtomicU32,
}

impl std::fmt::Debug for Param {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Param")
            .field("id", &self.id)
            .field("name", &self.name.to_string())
            .field("flags", &self.flags)
            .field("unit", &self.unit)
            .field("clump", &self.clump)
            .field("value", &self.value())
            .finish_non_exhaustive()
    }
}

impl Param {
    /// The value hosts read, in the parameter's plain range. `[realtime-safe]`
    pub fn value(&self) -> f32 {
        f32::from_bits(self.value.load(Ordering::Acquire))
    }

    /// Stores the value hosts read; tells the plugin nothing. `[realtime-safe]`
    pub fn set_value(&self, value: f32) {
        self.value.store(value.to_bits(), Ordering::Release);
    }

    /// `value` as the plugin holds it: within the range, and rounded to a whole step for a
    /// stepped parameter, so a host reads back what the plugin has. `[realtime-safe]`
    pub fn quantize(&self, value: f32) -> f32 {
        let (min, max) = (self.info.min_value, self.info.max_value);
        // max/min, not clamp: a range with min > max mustn't panic on the render thread.
        let clamped = f64::from(value).max(min).min(max);
        if self.info.flags.is_stepped {
            clamped.round() as f32
        } else {
            clamped as f32
        }
    }

    /// The unit's name for hosts to show, for a unit AU has no type for
    /// ([`AudioUnitParameterUnit::CustomUnit`]).
    pub fn unit_name(&self) -> Option<&str> {
        (self.unit == AudioUnitParameterUnit::CustomUnit).then(|| self.info.unit.trim())
    }

    /// Whether the value is one of a list of named steps.
    pub fn is_indexed(&self) -> bool {
        self.unit == AudioUnitParameterUnit::Indexed
    }
}

/// Clump IDs, by module path. They outlive the rescan that made them: a host keeps the ID
/// it read and asks for its name whenever it likes, so a path keeps its ID and the list
/// only grows.
#[derive(Debug, Default)]
pub struct Clumps(Mutex<Vec<String>>);

impl Clumps {
    fn id(&self, path: &str) -> u32 {
        let mut paths = self.0.lock();
        let index = match paths.iter().position(|known| known == path) {
            Some(index) => index,
            None => {
                paths.push(path.to_owned());
                paths.len() - 1
            }
        };
        index as u32 + 1
    }

    /// The module path clump `id` names; `None` for 0 or an ID never handed out.
    pub fn name(&self, id: u32) -> Option<String> {
        self.0.lock().get((id as usize).checked_sub(1)?).cloned()
    }
}

// SAFETY: the names are immutable CFStrings, which CoreFoundation lets any thread read; the
// values are atomics.
unsafe impl Send for ParamTable {}
// SAFETY: as above.
unsafe impl Sync for ParamTable {}

/// Every parameter of one plugin instance, by ID, read once per rescan and swapped whole.
pub struct ParamTable {
    /// Sorted by ID, the order `AUBase` lists a unit's parameters in.
    params: Vec<Param>,
    /// The bypass parameter's ID.
    pub bypass: Option<u32>,
}

impl std::fmt::Debug for ParamTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParamTable")
            .field("params", &self.params.len())
            .field("bypass", &self.bypass)
            .finish()
    }
}

impl ParamTable {
    /// Reads every parameter. `[main-thread]`
    pub fn build(params: &dyn PluginParamsQuery, clumps: &Clumps) -> Self {
        let mut table = Vec::new();
        let mut bypass = None;
        for index in 0..params.count() {
            let Some(info) = params.get_info(index) else {
                continue;
            };
            let Ok(value) = params.get_value(info.id) else {
                continue;
            };
            let has_text = params.value_to_text(info.id, info.default_value).is_ok();
            let clump = if info.module.is_empty() {
                0
            } else {
                clumps.id(&info.module)
            };
            if info.flags.is_bypass {
                bypass = Some(info.id);
            }
            table.push(Param {
                id: info.id,
                name: CFString::from_str(if info.name.is_empty() {
                    "Parameter"
                } else {
                    &info.name
                }),
                flags: flags(&info, has_text) | display_flag(params.display_curve(info.id)),
                unit: unit(&info),
                clump,
                value: AtomicU32::new((value as f32).to_bits()),
                info,
            });
        }
        table.sort_by_key(|param| param.id);
        Self {
            params: table,
            bypass,
        }
    }

    /// The parameters in ascending ID order.
    pub fn iter(&self) -> impl Iterator<Item = &Param> {
        self.params.iter()
    }

    /// Whether the plugin has no parameters.
    pub fn is_empty(&self) -> bool {
        self.params.is_empty()
    }

    /// How many parameters the plugin has.
    pub fn len(&self) -> usize {
        self.params.len()
    }

    /// The parameter `id`, or `None` when the plugin has none by that ID. `[realtime-safe]`
    pub fn get(&self, id: u32) -> Option<&Param> {
        self.params
            .binary_search_by_key(&id, |param| param.id)
            .ok()
            .map(|index| &self.params[index])
    }

    /// Reads every value from the plugin again (after a state load or a preset).
    pub fn sync_values(&self, params: &dyn PluginParamsQuery) {
        for param in &self.params {
            if let Ok(value) = params.get_value(param.id) {
                param.set_value(value as f32);
            }
        }
    }

    /// The parameters hosts show in an overview of the plugin (`ParametersForOverview`),
    /// at most `count`: those on its controller pages, in page order, then the others a
    /// generic editor shows that can be automated, by ID. Hidden ones are left out.
    pub fn overview(&self, pages: &[CurrentRemoteControlsPage], count: usize) -> Vec<u32> {
        let visible = |param: &Param| !param.info.flags.is_hidden;
        let on_pages = pages
            .iter()
            .flat_map(|page| page.params)
            .filter_map(|id| self.get(id))
            .filter(|param| visible(param));
        let others = self.params.iter().filter(|param| {
            visible(param)
                && !param.info.flags.hide_in_generic_ui
                && param.info.flags.is_automatable
        });
        let mut ids: Vec<u32> = Vec::new();
        for param in on_pages.chain(others) {
            if ids.len() >= count {
                break;
            }
            if !ids.contains(&param.id) {
                ids.push(param.id);
            }
        }
        ids
    }

    /// Whether `value` turns bypass on: at or above the midpoint of its range.
    pub fn is_bypassing(&self, value: f64) -> bool {
        self.bypass
            .and_then(|id| self.get(id))
            .is_some_and(|param| value >= 0.5 * (param.info.min_value + param.info.max_value))
    }
}

/// The flags the wrapper builds gave a parameter, so hosts and sessions see the same unit.
fn flags(info: &ParamInfo, has_text: bool) -> AudioUnitParameterOptions {
    let mut flags = AudioUnitParameterOptions(PARAMETER_FLAG_GLOBAL);
    if !info.flags.is_automatable {
        flags |= AudioUnitParameterOptions::Flag_NonRealTime;
    }
    if !info.flags.is_hidden {
        // A read-only parameter is an output of the plugin (a level, a gain reduction):
        // what AU calls a meter, and hosts show as one.
        flags |= AudioUnitParameterOptions::Flag_IsReadable;
        flags |= if info.flags.is_readonly {
            AudioUnitParameterOptions::Flag_MeterReadOnly
        } else {
            AudioUnitParameterOptions::Flag_IsWritable
        };
    }
    // Without it hosts quantise the parameter to 100 steps.
    flags |= AudioUnitParameterOptions::Flag_IsHighResolution;
    if has_text {
        flags |= AudioUnitParameterOptions::Flag_ValuesHaveStrings;
    }
    flags |= AudioUnitParameterOptions::Flag_HasCFNameString
        | AudioUnitParameterOptions::Flag_CFNameRelease;
    if info.flags.is_meta {
        flags |= AudioUnitParameterOptions::Flag_IsGlobalMeta;
    }
    // Obscure: hosts show it only in an expert view, if at all.
    if info.flags.is_hidden || info.flags.hide_in_generic_ui {
        flags |= AudioUnitParameterOptions::Flag_ExpertMode;
    }
    if !info.module.is_empty() {
        flags |= AudioUnitParameterOptions::Flag_HasClump;
    }
    flags
}

/// AU's flag for the curve a host's own control follows. AU names what the host does to the
/// value to get the travel: a value that grows with the travel squared is shown through its
/// square root.
fn display_flag(curve: DisplayCurve) -> AudioUnitParameterOptions {
    match curve {
        DisplayCurve::Linear => AudioUnitParameterOptions(0),
        DisplayCurve::Logarithmic => AudioUnitParameterOptions::Flag_DisplayLogarithmic,
        DisplayCurve::Squared => AudioUnitParameterOptions::Flag_DisplaySquareRoot,
        DisplayCurve::Cubed => AudioUnitParameterOptions::Flag_DisplayCubeRoot,
        DisplayCurve::SquareRoot => AudioUnitParameterOptions::Flag_DisplaySquared,
        DisplayCurve::CubeRoot => AudioUnitParameterOptions::Flag_DisplayCubed,
    }
}

/// Stepped parameters are indexed (named values) or boolean, as in the wrapper builds; the
/// rest take the AU unit their unit text names, so hosts label and scale them (the wrapper
/// builds reported every one as generic).
fn unit(info: &ParamInfo) -> AudioUnitParameterUnit {
    if info.flags.is_stepped {
        return if info.min_value == 0.0 && info.max_value == 1.0 && !info.flags.is_enum {
            AudioUnitParameterUnit::Boolean
        } else {
            AudioUnitParameterUnit::Indexed
        };
    }
    unit_from_text(&info.unit)
}

/// The AU unit a plugin's unit text names ("dB", "Hz", "ms", ...); a custom unit, which
/// hosts label with the text itself ([`Param::unit_name`]), for any other; generic for none.
fn unit_from_text(text: &str) -> AudioUnitParameterUnit {
    match text.trim() {
        "dB" | "db" | "dBFS" => AudioUnitParameterUnit::Decibels,
        "Hz" | "hz" => AudioUnitParameterUnit::Hertz,
        "ms" => AudioUnitParameterUnit::Milliseconds,
        "s" | "sec" | "seconds" => AudioUnitParameterUnit::Seconds,
        "%" => AudioUnitParameterUnit::Percent,
        "ct" | "cents" => AudioUnitParameterUnit::Cents,
        "st" | "semitones" => AudioUnitParameterUnit::RelativeSemiTones,
        "°" | "deg" | "degrees" => AudioUnitParameterUnit::Degrees,
        "BPM" | "bpm" => AudioUnitParameterUnit::BPM,
        "oct" | "octaves" => AudioUnitParameterUnit::Octaves,
        "samples" | "smp" => AudioUnitParameterUnit::SampleFrames,
        "beats" => AudioUnitParameterUnit::Beats,
        ":1" | "ratio" => AudioUnitParameterUnit::Ratio,
        "" => AudioUnitParameterUnit::Generic,
        _ => AudioUnitParameterUnit::CustomUnit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::ParamFlags;

    fn info(flags: ParamFlags, min: f64, max: f64, module: &str, unit: &str) -> ParamInfo {
        ParamInfo {
            id: 1,
            name: "Gain".into(),
            module: module.into(),
            unit: unit.into(),
            min_value: min,
            max_value: max,
            default_value: min,
            flags,
        }
    }

    #[test]
    fn display_curves_become_the_flags_hosts_invert() {
        assert_eq!(display_flag(DisplayCurve::Linear).0, 0);
        assert_eq!(
            display_flag(DisplayCurve::Logarithmic),
            AudioUnitParameterOptions::Flag_DisplayLogarithmic
        );
        assert_eq!(
            display_flag(DisplayCurve::Squared),
            AudioUnitParameterOptions::Flag_DisplaySquareRoot
        );
        assert_eq!(
            display_flag(DisplayCurve::CubeRoot),
            AudioUnitParameterOptions::Flag_DisplayCubed
        );
    }

    #[test]
    fn flags_match_the_wrapper_builds() {
        let automatable = ParamFlags {
            is_automatable: true,
            ..ParamFlags::default()
        };
        let visible = flags(&info(automatable, 0.0, 1.0, "", ""), true);
        assert_eq!(visible.0, 0xc8a0_0011);
        let meter = ParamFlags {
            is_readonly: true,
            is_meta: true,
            ..ParamFlags::default()
        };
        let meter = flags(&info(meter, 0.0, 1.0, "Out", ""), false);
        assert!(meter.contains(AudioUnitParameterOptions::Flag_MeterReadOnly));
        assert!(meter.contains(AudioUnitParameterOptions::Flag_NonRealTime));
        assert!(meter.contains(AudioUnitParameterOptions::Flag_IsGlobalMeta));
        assert!(meter.contains(AudioUnitParameterOptions::Flag_HasClump));
        assert!(!meter.contains(AudioUnitParameterOptions::Flag_IsWritable));
        let hidden = ParamFlags {
            is_hidden: true,
            ..ParamFlags::default()
        };
        let hidden = flags(&info(hidden, 0.0, 1.0, "", ""), false);
        assert!(!hidden.contains(AudioUnitParameterOptions::Flag_IsReadable));
        assert!(hidden.contains(AudioUnitParameterOptions::Flag_ExpertMode));
        let generic_hidden = ParamFlags {
            hide_in_generic_ui: true,
            ..automatable
        };
        let generic_hidden = flags(&info(generic_hidden, 0.0, 1.0, "", ""), false);
        assert!(generic_hidden.contains(AudioUnitParameterOptions::Flag_ExpertMode));
        assert!(generic_hidden.contains(AudioUnitParameterOptions::Flag_IsWritable));
        assert!(!visible.contains(AudioUnitParameterOptions::Flag_ExpertMode));
    }

    #[test]
    fn stepped_parameters_are_boolean_or_indexed_and_units_follow_the_text() {
        let stepped = ParamFlags {
            is_stepped: true,
            ..ParamFlags::default()
        };
        assert_eq!(
            unit(&info(stepped, 0.0, 1.0, "", "")),
            AudioUnitParameterUnit::Boolean
        );
        let choice = ParamFlags {
            is_stepped: true,
            is_enum: true,
            ..ParamFlags::default()
        };
        assert_eq!(
            unit(&info(choice, 0.0, 1.0, "", "")),
            AudioUnitParameterUnit::Indexed
        );
        assert_eq!(
            unit(&info(ParamFlags::default(), -60.0, 12.0, "", "dB")),
            AudioUnitParameterUnit::Decibels
        );
        assert_eq!(
            unit(&info(ParamFlags::default(), 0.0, 1.0, "", "widgets")),
            AudioUnitParameterUnit::CustomUnit
        );
        assert_eq!(
            unit(&info(ParamFlags::default(), 0.0, 1.0, "", "")),
            AudioUnitParameterUnit::Generic
        );
        let custom = param(ParamFlags::default(), 0.0, 1.0);
        assert_eq!(custom.unit_name(), None, "no unit text");
    }

    fn param(flags: ParamFlags, min: f64, max: f64) -> Param {
        let info = info(flags, min, max, "", "");
        Param {
            id: info.id,
            name: CFString::from_str("Gain"),
            flags: AudioUnitParameterOptions(0),
            unit: unit(&info),
            clump: 0,
            value: AtomicU32::new(0),
            info,
        }
    }

    #[test]
    fn host_values_are_clamped_and_stepped_ones_rounded() {
        let stepped = ParamFlags {
            is_stepped: true,
            ..ParamFlags::default()
        };
        let bypass = param(stepped, 0.0, 1.0);
        assert_eq!(bypass.quantize(0.35), 0.0);
        assert_eq!(bypass.quantize(0.5), 1.0);
        assert_eq!(bypass.quantize(7.0), 1.0);
        let mode = param(stepped, 0.0, 4.0);
        assert_eq!(mode.quantize(2.6), 3.0);
        assert_eq!(mode.quantize(-3.0), 0.0);
        let gain = param(ParamFlags::default(), -60.0, 12.0);
        assert_eq!(gain.quantize(0.35), 0.35);
        assert_eq!(gain.quantize(40.0), 12.0);
        assert_eq!(gain.quantize(-100.0), -60.0);
        // A range given upside down doesn't panic.
        assert_eq!(param(ParamFlags::default(), 1.0, 0.0).quantize(0.5), 0.0);
    }

    #[test]
    fn a_unit_au_has_no_type_for_is_named_by_its_text() {
        let mut furlongs = param(ParamFlags::default(), 0.0, 1.0);
        furlongs.info.unit = " furlongs ".into();
        furlongs.unit = unit(&furlongs.info);
        assert_eq!(furlongs.unit_name(), Some("furlongs"));
        let mut decibels = param(ParamFlags::default(), 0.0, 1.0);
        decibels.info.unit = "dB".into();
        decibels.unit = unit(&decibels.info);
        assert_eq!(decibels.unit_name(), None, "hosts name their own units");
    }

    #[test]
    fn the_overview_starts_with_the_controller_pages_then_fills_in_by_id() {
        let with = |id: u32, flags: ParamFlags| {
            let mut param = param(flags, 0.0, 1.0);
            param.id = id;
            param.info.id = id;
            param
        };
        let automatable = ParamFlags {
            is_automatable: true,
            ..ParamFlags::default()
        };
        let table = ParamTable {
            params: vec![
                with(1, automatable),
                with(2, ParamFlags::default()),
                with(
                    3,
                    ParamFlags {
                        is_hidden: true,
                        ..automatable
                    },
                ),
                with(
                    4,
                    ParamFlags {
                        hide_in_generic_ui: true,
                        ..automatable
                    },
                ),
                with(5, automatable),
            ],
            bypass: None,
        };
        let page = |params: [u32; 8]| CurrentRemoteControlsPage {
            section: String::new(),
            id: 0,
            name: String::new(),
            params,
        };
        let empty = nova_plugin_api::RemoteControlsPage::EMPTY_SLOT;
        let pages = [page([5, 3, 2, empty, 5, empty, empty, empty])];
        // A page's own parameters even when not automatable; never a hidden one.
        assert_eq!(table.overview(&pages, usize::MAX), [5, 2, 1]);
        assert_eq!(table.overview(&pages, 2), [5, 2]);
        assert_eq!(table.overview(&[], usize::MAX), [1, 5]);
        assert!(table.overview(&[], 0).is_empty());
    }

    #[test]
    fn clump_ids_follow_first_use_and_survive_a_rescan() {
        let clumps = Clumps::default();
        assert_eq!(clumps.id("Oscillator"), 1);
        assert_eq!(clumps.id("Filter"), 2);
        assert_eq!(clumps.id("Oscillator"), 1);
        assert_eq!(clumps.name(2).as_deref(), Some("Filter"));
        assert_eq!(clumps.name(0), None);
        assert_eq!(clumps.name(3), None);
    }
}
