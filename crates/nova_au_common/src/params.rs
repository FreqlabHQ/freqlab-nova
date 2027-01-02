//! The parameter table the unit answers from: AU parameter IDs (the plugin's own), their
//! info, flags, units and clumps as the wrapper builds reported them, and each value for a
//! realtime-safe `AudioUnitGetParameter`.
//!
//! Logic and GarageBand store automation by a parameter's position in the list, not its
//! ID, so the list follows the plugin's release order (`PluginParamsQuery::release_order`):
//! a new parameter comes last, and one the plugin no longer has keeps its place as a
//! hidden placeholder ([`Param::is_retired`]). A plugin without that order is listed by ID.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use nova_format_runtime::au_param;
use nova_plugin_api::{
    CurrentRemoteControlsPage, DisplayCurve, MeterKind, ParamInfo, PluginParamsQuery,
};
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
    /// A placeholder for a parameter the plugin no longer has.
    retired: bool,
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
    /// The placeholder that keeps the place of `id`, a parameter the plugin no longer has:
    /// hidden, neither readable nor writable, and never sent to the plugin.
    fn retired(id: u32) -> Self {
        let info = ParamInfo {
            id,
            name: String::new(),
            module: String::new(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
            flags: nova_plugin_api::ParamFlags {
                is_hidden: true,
                ..nova_plugin_api::ParamFlags::default()
            },
        };
        Self {
            id,
            name: CFString::from_str("Unused"),
            flags: flags(&info, false),
            unit: AudioUnitParameterUnit::Generic,
            clump: 0,
            retired: true,
            value: AtomicU32::new(0),
            info,
        }
    }

    /// Whether this is a placeholder for a parameter the plugin no longer has: a host's
    /// value for it is taken and dropped.
    pub fn is_retired(&self) -> bool {
        self.retired
    }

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
        au_param::unit_name(&self.info)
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
    /// In the order hosts list them (see the module).
    params: Vec<Param>,
    /// Each parameter's ID and index in `params`, sorted by ID.
    by_id: Vec<(u32, usize)>,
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
            let Some(mut info) = params.get_info(index) else {
                continue;
            };
            let meter = params.meter(info.id);
            // A meter is an output of the plugin whatever its flags say.
            info.flags.is_readonly |= meter.is_some();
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
            let (unit, display) = unit_and_display(&info, meter, params.display_curve(info.id));
            table.push(Param {
                id: info.id,
                name: CFString::from_str(if info.name.is_empty() {
                    "Parameter"
                } else {
                    &info.name
                }),
                flags: flags(&info, has_text) | display,
                unit,
                clump,
                retired: false,
                value: AtomicU32::new((value as f32).to_bits()),
                info,
            });
        }
        Self::in_order(table, &params.release_order(), bypass)
    }

    /// The table of `params` in `order` (by ID without one), with a placeholder for each
    /// ID in `order` that isn't among them; IDs `order` doesn't have come last, by ID.
    fn in_order(mut params: Vec<Param>, order: &[u32], bypass: Option<u32>) -> Self {
        let position: HashMap<u32, usize> = order
            .iter()
            .enumerate()
            .map(|(index, &id)| (id, index))
            .collect();
        for &id in order {
            if !params.iter().any(|param| param.id == id) {
                params.push(Param::retired(id));
            }
        }
        params.sort_by_key(|param| {
            (
                position.get(&param.id).copied().unwrap_or(usize::MAX),
                param.id,
            )
        });
        let mut by_id: Vec<(u32, usize)> = params
            .iter()
            .enumerate()
            .map(|(index, param)| (param.id, index))
            .collect();
        by_id.sort_unstable();
        Self {
            params,
            by_id,
            bypass,
        }
    }

    /// The parameters in the order hosts list them.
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
        self.by_id
            .binary_search_by_key(&id, |&(id, _)| id)
            .ok()
            .map(|found| &self.params[self.by_id[found].1])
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

/// The unit and display flag a parameter is reported with
/// (`nova_format_runtime::au_param::unit_and_display`, shared with the wrapper build).
fn unit_and_display(
    info: &ParamInfo,
    meter: Option<MeterKind>,
    curve: DisplayCurve,
) -> (AudioUnitParameterUnit, AudioUnitParameterOptions) {
    let (unit, display) = au_param::unit_and_display(info, meter.is_some(), curve);
    (
        AudioUnitParameterUnit(unit),
        AudioUnitParameterOptions(display),
    )
}

/// AU's flag for the curve a host's own control follows (`nova_format_runtime::au_param`,
/// shared with the wrapper build).
#[cfg(test)]
fn display_flag(curve: DisplayCurve) -> AudioUnitParameterOptions {
    AudioUnitParameterOptions(au_param::display_flags(curve))
}

/// The AU unit hosts label and scale the parameter with (`nova_format_runtime::au_param`,
/// shared with the wrapper build).
#[cfg(test)]
fn unit(info: &ParamInfo) -> AudioUnitParameterUnit {
    AudioUnitParameterUnit(au_param::unit_of(info))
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
    fn meters_are_shown_in_db_or_as_linear_gain_on_a_log_scale() {
        let readonly = ParamFlags {
            is_readonly: true,
            ..ParamFlags::default()
        };
        let gain = |min, max, unit| {
            unit_and_display(
                &info(readonly, min, max, "", unit),
                Some(MeterKind::Output),
                DisplayCurve::Linear,
            )
        };
        assert_eq!(
            gain(0.0, 1.0, ""),
            (
                AudioUnitParameterUnit::LinearGain,
                AudioUnitParameterOptions::Flag_DisplayLogarithmic
            )
        );
        assert_eq!(
            gain(-60.0, 6.0, "dB"),
            (
                AudioUnitParameterUnit::Decibels,
                AudioUnitParameterOptions(0)
            )
        );
        // A unitless meter with negative values is no gain: generic, as any parameter.
        assert_eq!(
            gain(-1.0, 1.0, ""),
            (
                AudioUnitParameterUnit::Generic,
                AudioUnitParameterOptions(0)
            )
        );
        assert_eq!(
            gain(0.0, 100.0, "%"),
            (
                AudioUnitParameterUnit::Percent,
                AudioUnitParameterOptions(0)
            )
        );
        // A read-only parameter that is no meter keeps its own unit and curve.
        assert_eq!(
            unit_and_display(
                &info(readonly, 0.0, 1.0, "", ""),
                None,
                DisplayCurve::Squared
            ),
            (
                AudioUnitParameterUnit::Generic,
                AudioUnitParameterOptions::Flag_DisplaySquareRoot
            )
        );
        let meter_flags = flags(&info(readonly, 0.0, 1.0, "", ""), true);
        assert!(meter_flags.contains(AudioUnitParameterOptions::Flag_MeterReadOnly));
        assert!(!meter_flags.contains(AudioUnitParameterOptions::Flag_IsWritable));
    }

    #[test]
    fn a_meter_is_reported_read_only_with_its_unit() {
        use nova_plugin_api::PluginResult;

        /// Parameter 1, an output level without a unit the plugin forgot to mark
        /// read-only; parameter 2, a gain reduction in dB.
        struct Meters;
        impl PluginParamsQuery for Meters {
            fn count(&self) -> u32 {
                2
            }
            fn get_info(&self, index: u32) -> Option<ParamInfo> {
                let unit = if index == 0 { "" } else { "dB" };
                let mut info = info(ParamFlags::default(), 0.0, 1.0, "", unit);
                info.id = index + 1;
                Some(info)
            }
            fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
                Ok(0.0)
            }
            fn value_to_text(&self, _param_id: u32, value: f64) -> PluginResult<String> {
                Ok(value.to_string())
            }
            fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
                Ok(0.0)
            }
            fn meter(&self, param_id: u32) -> Option<MeterKind> {
                Some(if param_id == 1 {
                    MeterKind::Output
                } else {
                    MeterKind::GainReduction
                })
            }
        }

        let table = ParamTable::build(&Meters, &Clumps::default());
        let level = table.get(1).expect("the level meter");
        assert_eq!(level.unit, AudioUnitParameterUnit::LinearGain);
        assert!(
            level
                .flags
                .contains(AudioUnitParameterOptions::Flag_DisplayLogarithmic)
        );
        assert!(
            level
                .flags
                .contains(AudioUnitParameterOptions::Flag_MeterReadOnly)
        );
        assert!(
            !level
                .flags
                .contains(AudioUnitParameterOptions::Flag_IsWritable)
        );
        let reduction = table.get(2).expect("the gain-reduction meter");
        assert_eq!(reduction.unit, AudioUnitParameterUnit::Decibels);
        assert!(
            !reduction
                .flags
                .contains(AudioUnitParameterOptions::Flag_DisplayLogarithmic)
        );
        assert!(
            reduction
                .flags
                .contains(AudioUnitParameterOptions::Flag_MeterReadOnly)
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
        // Steps from 0 are indexed; from elsewhere, the number's own unit.
        assert_eq!(
            unit(&info(stepped, 0.0, 15.0, "", "")),
            AudioUnitParameterUnit::Indexed
        );
        assert_eq!(
            unit(&info(stepped, 1.0, 16.0, "", "")),
            AudioUnitParameterUnit::Generic
        );
        assert_eq!(
            unit(&info(stepped, -24.0, 24.0, "", "st")),
            AudioUnitParameterUnit::RelativeSemiTones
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
            retired: false,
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
        let table = ParamTable::in_order(
            vec![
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
            &[],
            None,
        );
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
    fn parameters_are_listed_in_release_order_and_a_retired_one_keeps_its_place() {
        let with = |id: u32| {
            let mut param = param(ParamFlags::default(), 0.0, 1.0);
            param.id = id;
            param.info.id = id;
            param
        };
        let ids = |table: &ParamTable| table.iter().map(|param| param.id).collect::<Vec<_>>();
        // Without an order, by ID.
        let by_id = ParamTable::in_order(vec![with(30), with(10), with(20)], &[], None);
        assert_eq!(ids(&by_id), [10, 20, 30]);
        // 20 was released first, 10 second; 40 is gone; 30 is new to this build.
        let ordered = ParamTable::in_order(vec![with(30), with(10), with(20)], &[20, 40, 10], None);
        assert_eq!(ids(&ordered), [20, 40, 10, 30]);
        let retired = ordered.get(40).expect("a placeholder");
        assert!(retired.is_retired());
        assert!(
            !retired
                .flags
                .contains(AudioUnitParameterOptions::Flag_IsReadable)
        );
        assert!(
            !retired
                .flags
                .contains(AudioUnitParameterOptions::Flag_IsWritable)
        );
        assert!(
            retired
                .flags
                .contains(AudioUnitParameterOptions::Flag_ExpertMode)
        );
        assert!(!ordered.get(10).expect("a parameter").is_retired());
        assert!(ordered.get(50).is_none());
        // Hosts' overviews leave the placeholder out.
        assert_eq!(ordered.overview(&[], usize::MAX), Vec::<u32>::new());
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

    /// The numbers the wrapper build gets through `au_param` are the SDK's.
    #[test]
    fn the_shared_unit_and_curve_numbers_are_the_sdks() {
        use AudioUnitParameterOptions as Flag;
        use AudioUnitParameterUnit as Unit;
        use au_param::{display, unit};
        let units = [
            (unit::GENERIC, Unit::Generic),
            (unit::INDEXED, Unit::Indexed),
            (unit::BOOLEAN, Unit::Boolean),
            (unit::PERCENT, Unit::Percent),
            (unit::SECONDS, Unit::Seconds),
            (unit::SAMPLE_FRAMES, Unit::SampleFrames),
            (unit::HERTZ, Unit::Hertz),
            (unit::CENTS, Unit::Cents),
            (unit::RELATIVE_SEMITONES, Unit::RelativeSemiTones),
            (unit::DECIBELS, Unit::Decibels),
            (unit::DEGREES, Unit::Degrees),
            (unit::OCTAVES, Unit::Octaves),
            (unit::BPM, Unit::BPM),
            (unit::BEATS, Unit::Beats),
            (unit::MILLISECONDS, Unit::Milliseconds),
            (unit::RATIO, Unit::Ratio),
            (unit::CUSTOM_UNIT, Unit::CustomUnit),
        ];
        for (shared, sdk) in units {
            assert_eq!(shared, sdk.0);
        }
        assert_eq!(display::SQUARE_ROOT, Flag::Flag_DisplaySquareRoot.0);
        assert_eq!(display::SQUARED, Flag::Flag_DisplaySquared.0);
        assert_eq!(display::CUBED, Flag::Flag_DisplayCubed.0);
        assert_eq!(display::CUBE_ROOT, Flag::Flag_DisplayCubeRoot.0);
        assert_eq!(display::LOGARITHMIC, Flag::Flag_DisplayLogarithmic.0);
    }
}
