//! The parameters, units and program lists the controller shows: the plugin's parameters,
//! the hidden MIDI controller proxies, and the preset selector.
//!
//! Compatibility-critical: IDs, steps, flags, normalisation and units are clap-wrapper's,
//! so automation and MIDI mappings recorded with its builds address the same parameters.
//! The plugin's parameter IDs are its own (top bit cleared, as the SDK requires); the
//! proxies count up from `0xb00000` (130 controllers, then a program change, per channel),
//! skipping IDs the plugin holds; the selector takes the first free ID from `0xc00000`.

use std::sync::atomic::{AtomicU64, Ordering};

use nova_plugin_api::{PARAM_ID_MASK, ParamInfo, PluginParamsQuery};
use vst3::Steinberg::Vst::ControllerNumbers_;
use vst3::Steinberg::Vst::ParameterInfo_::ParameterFlags_::{
    kCanAutomate, kIsBypass, kIsHidden, kIsList, kIsProgramChange, kIsReadOnly, kIsWrapAround,
};

const MIDI_PROXY_FIRST_ID: u32 = 0x00b0_0000;
const PRESET_SELECTOR_FIRST_ID: u32 = 0x00c0_0000;
/// The ID of the program list that carries a plugin's key names when it has no other
/// (`ProgramList::Notes`). Program lists aren't parameters; this one has none.
const NOTE_LIST_ID: i32 = 0x00d0_0000;
/// VST3's controller numbers: CC 0..=127, aftertouch, pitch bend.
pub(crate) const CONTROLLERS: usize = ControllerNumbers_::kCountCtrlNumber as usize;
pub(crate) const PROGRAM_CHANGE: i16 = ControllerNumbers_::kCtrlProgramChange as i16;
pub(crate) const PITCH_BEND: i16 = ControllerNumbers_::kPitchBend as i16;
pub(crate) const AFTERTOUCH: i16 = ControllerNumbers_::kAfterTouch as i16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ParamKind {
    /// One of the plugin's own, with its range.
    Plugin { min: f64, max: f64 },
    /// A hidden proxy for a MIDI controller (or program change) on `channel`.
    Midi { channel: u8, controller: i16 },
    /// The program list's selector; its value is the preset index.
    PresetSelector,
}

pub(crate) struct Param {
    pub(crate) id: u32,
    /// The plugin's own ID (with its top bit, if it had one), for plugin parameters.
    pub(crate) plugin_id: u32,
    pub(crate) title: String,
    pub(crate) short_title: String,
    /// `ParameterInfo::units`: empty when the value text carries the unit already.
    pub(crate) units: String,
    pub(crate) step_count: i32,
    pub(crate) default_normalized: f64,
    pub(crate) unit_id: i32,
    pub(crate) flags: i32,
    pub(crate) kind: ParamKind,
    /// The value the controller shows, normalised (`f64` bits).
    normalized: AtomicU64,
}

impl Param {
    fn range(&self) -> (f64, f64) {
        match self.kind {
            ParamKind::Plugin { min, max } => (min, max),
            ParamKind::Midi { controller, .. } if controller == PITCH_BEND => (0.0, 16383.0),
            ParamKind::Midi { .. } => (0.0, 127.0),
            ParamKind::PresetSelector => (0.0, f64::from(self.step_count)),
        }
    }

    /// A normalised value in the plugin's units (clap-wrapper's `asClapValue`: no rounding
    /// for stepped parameters, so the plugin sees what the host sent).
    pub(crate) fn plain(&self, normalized: f64) -> f64 {
        let (min, max) = self.range();
        if self.step_count > 0 {
            normalized * f64::from(self.step_count) + min
        } else {
            normalized * (max - min) + min
        }
    }

    /// A value in the plugin's units, normalised (clap-wrapper's `asVst3Value`).
    pub(crate) fn normalize(&self, plain: f64) -> f64 {
        let (min, max) = self.range();
        if self.step_count > 0 {
            (plain - min).floor() / f64::from(self.step_count)
        } else if max - min <= 0.0 {
            0.0
        } else {
            (plain - min) / (max - min)
        }
    }

    pub(crate) fn normalized(&self) -> f64 {
        f64::from_bits(self.normalized.load(Ordering::Relaxed))
    }

    pub(crate) fn set_normalized(&self, value: f64) {
        self.normalized.store(value.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn is_plugin_owned(&self) -> bool {
        matches!(self.kind, ParamKind::Plugin { .. })
    }
}

pub(crate) struct Unit {
    pub(crate) id: i32,
    pub(crate) parent: i32,
    pub(crate) name: String,
    pub(crate) program_list: i32,
}

pub(crate) enum ProgramList {
    /// A MIDI channel's program changes: 128 programs named "Program 1".."Program 128".
    MidiChannel { id: i32, channel: u8 },
    /// The plugin's factory presets.
    Presets { id: i32, names: Vec<String> },
    /// The keys' names alone, for a plugin with names and no other list: VST3 hosts read
    /// key names (a drum map) from a program list. One program, selected by no parameter.
    Notes,
}

impl ProgramList {
    pub(crate) fn id(&self) -> i32 {
        match self {
            Self::MidiChannel { id, .. } | Self::Presets { id, .. } => *id,
            Self::Notes => NOTE_LIST_ID,
        }
    }

    pub(crate) fn name(&self) -> &str {
        match self {
            Self::MidiChannel { .. } => "Program Changes",
            Self::Presets { .. } => "Presets",
            Self::Notes => "Notes",
        }
    }

    pub(crate) fn count(&self) -> i32 {
        match self {
            Self::MidiChannel { .. } => 128,
            Self::Presets { names, .. } => names.len() as i32,
            Self::Notes => 1,
        }
    }

    pub(crate) fn program_name(&self, index: i32) -> Option<String> {
        match self {
            Self::MidiChannel { .. } => (0..128)
                .contains(&index)
                .then(|| format!("Program {}", index + 1)),
            Self::Presets { names, .. } => usize::try_from(index)
                .ok()
                .and_then(|index| names.get(index).cloned()),
            Self::Notes => (index == 0).then(|| "Default".to_string()),
        }
    }
}

/// What [`ParamTable::build`] reads besides the parameters.
pub(crate) struct TableSources<'a> {
    pub(crate) params: &'a dyn PluginParamsQuery,
    /// Map MIDI controllers to hidden proxies (a note input that takes MIDI).
    pub(crate) midi_proxies: bool,
    pub(crate) midi_channels: u8,
    /// The plugin loads presets, and these are their names: the factory presets, then the
    /// user's.
    pub(crate) presets: Option<Vec<String>>,
    /// The plugin names keys: they need a program list, made for them if there is none.
    pub(crate) note_names: bool,
    pub(crate) mpe: bool,
    /// Parameter IDs in the order of the plugin's remote-control pages, listed first
    /// (`quirks::list_pages_first`).
    pub(crate) page_order: Vec<u32>,
}

pub(crate) struct ParamTable {
    params: Vec<Param>,
    /// Indices into `params`, sorted by ID: lookups on the audio thread don't allocate.
    by_id: Vec<(u32, usize)>,
    units: Vec<Unit>,
    program_lists: Vec<ProgramList>,
    /// `[channel][controller]` proxy IDs; the last column is the program change.
    midi_ids: Vec<[u32; CONTROLLERS + 1]>,
    midi_units: Vec<i32>,
    selector: Option<u32>,
    /// The plugin plays MPE: the controller lists note expressions.
    mpe: bool,
}

impl ParamTable {
    pub(crate) fn build(sources: &TableSources<'_>) -> Self {
        let mut table = Self {
            params: Vec::new(),
            by_id: Vec::new(),
            units: vec![Unit {
                id: 0,
                parent: -1,
                name: "Root".into(),
                program_list: -1,
            }],
            program_lists: Vec::new(),
            midi_ids: Vec::new(),
            midi_units: Vec::new(),
            selector: None,
            mpe: sources.mpe,
        };
        let mut module_units = ModuleUnits::default();
        // Units are numbered in the plugin's order, as in the wrapper builds, before the
        // parameters are reordered.
        let mut params: Vec<Param> = (0..sources.params.count())
            .filter_map(|index| sources.params.get_info(index))
            .map(|info| {
                let unit_id = if info.module.is_empty() {
                    0
                } else {
                    module_units.unit_for(&info.module, &mut table.units)
                };
                let short_title = sources
                    .params
                    .short_name(info.id, 8)
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| info.name.clone());
                let mut param = plugin_param(&info, unit_id, short_title);
                param.units = units_text(sources.params, &info);
                param
            })
            .collect();
        crate::quirks::list_pages_first(&mut params, &sources.page_order, |param| param.plugin_id);
        for param in params {
            table.push(param);
        }
        if sources.midi_proxies {
            table.add_midi_proxies(sources.midi_channels);
        }
        if let Some(presets) = &sources.presets {
            table.add_preset_selector(presets);
        }
        if sources.note_names && table.program_lists.is_empty() {
            table.units[0].program_list = NOTE_LIST_ID;
            table.program_lists.push(ProgramList::Notes);
        }
        table
    }

    /// Adds `param`, unless the table holds its ID already: a host must never be listed
    /// two parameters with one ID.
    fn push(&mut self, param: Param) {
        let id = param.id;
        let at = self.by_id.partition_point(|&(other, _)| other < id);
        if self.by_id.get(at).is_some_and(|&(other, _)| other == id) {
            log::warn!(
                "vst3: two parameters have ID {id} ({:?} is left out; IDs are 31 bits here)",
                param.title
            );
            return;
        }
        self.by_id.insert(at, (id, self.params.len()));
        self.params.push(param);
    }

    fn holds(&self, id: u32) -> bool {
        self.by_id.binary_search_by_key(&id, |&(id, _)| id).is_ok()
    }

    fn add_midi_proxies(&mut self, channels: u8) {
        let mut next = MIDI_PROXY_FIRST_ID;
        let mut take = |table: &Self| {
            while table.holds(next) {
                next += 1;
            }
            next += 1;
            next - 1
        };
        for channel in 0..channels {
            let unit_id = self.units.len() as i32;
            let mut ids = [0; CONTROLLERS + 1];
            for (controller, slot) in ids.iter_mut().enumerate() {
                let controller = if controller == CONTROLLERS {
                    PROGRAM_CHANGE
                } else {
                    controller as i16
                };
                *slot = take(self);
                self.push(midi_proxy(*slot, channel, controller, unit_id));
            }
            let program_change = ids[CONTROLLERS];
            self.program_lists.push(ProgramList::MidiChannel {
                id: program_change as i32,
                channel,
            });
            self.units.push(Unit {
                id: unit_id,
                parent: 0,
                name: format!("MIDI Channel {}", channel + 1),
                program_list: program_change as i32,
            });
            self.midi_units.push(unit_id);
            self.midi_ids.push(ids);
        }
    }

    fn add_preset_selector(&mut self, presets: &[String]) {
        let mut id = PRESET_SELECTOR_FIRST_ID;
        while self.holds(id) {
            id += 1;
        }
        let count = presets.len() as i32;
        let mut flags = kIsProgramChange as i32 | kIsList as i32;
        if count == 0 {
            flags |= kIsHidden as i32;
        }
        self.push(Param {
            id,
            plugin_id: id,
            title: "Preset".into(),
            short_title: "Preset".into(),
            units: String::new(),
            step_count: (count - 1).max(0),
            default_normalized: 0.0,
            unit_id: 0,
            flags,
            kind: ParamKind::PresetSelector,
            normalized: AtomicU64::new(0),
        });
        self.units[0].program_list = id as i32;
        self.program_lists.push(ProgramList::Presets {
            id: id as i32,
            names: presets.to_vec(),
        });
        self.selector = Some(id);
    }

    pub(crate) fn len(&self) -> usize {
        self.params.len()
    }

    pub(crate) fn at(&self, index: usize) -> Option<&Param> {
        self.params.get(index)
    }

    /// `[realtime-safe]`
    pub(crate) fn get(&self, id: u32) -> Option<&Param> {
        let at = self.by_id.binary_search_by_key(&id, |&(id, _)| id).ok()?;
        self.params.get(self.by_id[at].1)
    }

    pub(crate) fn units(&self) -> &[Unit] {
        &self.units
    }

    pub(crate) fn program_lists(&self) -> &[ProgramList] {
        &self.program_lists
    }

    pub(crate) fn program_list(&self, id: i32) -> Option<&ProgramList> {
        self.program_lists.iter().find(|list| list.id() == id)
    }

    /// The MIDI channel whose program changes list `id` is.
    pub(crate) fn midi_channel_of_list(&self, id: i32) -> Option<u8> {
        match self.program_list(id)? {
            ProgramList::MidiChannel { channel, .. } => Some(*channel),
            ProgramList::Presets { .. } | ProgramList::Notes => None,
        }
    }

    pub(crate) fn selector(&self) -> Option<&Param> {
        self.selector.and_then(|id| self.get(id))
    }

    /// The proxy for `controller` (0..130, VST3's numbering) on `channel`.
    pub(crate) fn midi_proxy(&self, channel: usize, controller: usize) -> Option<u32> {
        self.midi_ids
            .get(channel)
            .and_then(|ids| ids[..CONTROLLERS].get(controller).copied())
    }

    pub(crate) fn midi_unit(&self, channel: usize) -> Option<i32> {
        self.midi_units.get(channel).copied()
    }

    pub(crate) fn mpe(&self) -> bool {
        self.mpe
    }

    /// The plugin's automatable parameters' normalised values, as `(id, value)`.
    pub(crate) fn plugin_values(&self) -> Vec<(u32, f64)> {
        self.params
            .iter()
            .filter(|param| param.is_plugin_owned() && param.flags & kCanAutomate as i32 != 0)
            .map(|param| (param.id, param.normalized()))
            .collect()
    }

    /// Re-reads the plugin's values into the controller's.
    pub(crate) fn sync_values(&self, params: &dyn PluginParamsQuery) {
        for param in self.params.iter().filter(|param| param.is_plugin_owned()) {
            if let Ok(value) = params.get_value(param.plugin_id) {
                param.set_normalized(param.normalize(value));
            }
        }
    }
}

fn plugin_param(info: &ParamInfo, unit_id: i32, short_title: String) -> Param {
    let flags = info.flags;
    let mut vst3_flags = 0;
    for (on, flag) in [
        (flags.is_hidden, kIsHidden),
        (flags.is_bypass, kIsBypass),
        // Meters and hidden parameters stay out of hosts' automation lists.
        (
            flags.is_automatable && !flags.is_readonly && !flags.is_hidden,
            kCanAutomate,
        ),
        (flags.is_readonly, kIsReadOnly),
        (flags.is_enum, kIsList),
        (flags.is_periodic, kIsWrapAround),
    ] {
        if on {
            vst3_flags |= flag as i32;
        }
    }
    let range = info.max_value - info.min_value;
    let step_count = if flags.is_stepped || flags.is_enum {
        range as i32
    } else {
        0
    };
    let default_normalized = if range > 0.0 {
        (info.default_value - info.min_value) / range
    } else {
        0.0
    };
    let param = Param {
        id: info.id & PARAM_ID_MASK,
        plugin_id: info.id,
        title: info.name.clone(),
        short_title,
        units: String::new(),
        step_count,
        default_normalized,
        unit_id,
        flags: vst3_flags,
        kind: ParamKind::Plugin {
            min: info.min_value,
            max: info.max_value,
        },
        // Set below, once the parameter can normalise its own default (stepped ones
        // round it).
        normalized: AtomicU64::new(0),
    };
    param.set_normalized(param.normalize(info.default_value));
    param
}

/// The units a host shows after the value text (`ParameterInfo::units`): the plugin's, unless
/// its value text already ends in them (Nova's own formatting writes "-6.0 dB"), which would
/// read "dB dB", or the unit names a kind of value rather than text to show (`pan` and
/// `note`, which format as "50L" or "C#3").
fn units_text(params: &dyn PluginParamsQuery, info: &ParamInfo) -> String {
    let unit = info.unit.trim();
    if unit.is_empty() || matches!(unit, "pan" | "note") {
        return String::new();
    }
    let carried = [info.min_value, info.default_value, info.max_value]
        .into_iter()
        .filter_map(|value| params.value_to_text(info.id, value).ok())
        .any(|text| text.contains(unit));
    if carried {
        String::new()
    } else {
        unit.to_string()
    }
}

fn midi_proxy(id: u32, channel: u8, controller: i16, unit_id: i32) -> Param {
    let mut flags = kIsHidden as i32;
    if controller == PROGRAM_CHANGE {
        flags |= kIsProgramChange as i32;
    }
    Param {
        id,
        plugin_id: id,
        title: "MIDI/controller".into(),
        short_title: "controller".into(),
        units: String::new(),
        step_count: if controller == PITCH_BEND { 16383 } else { 127 },
        default_normalized: 0.0,
        unit_id,
        flags,
        kind: ParamKind::Midi {
            channel,
            controller,
        },
        normalized: AtomicU64::new(0),
    }
}

/// clap-wrapper's units from module paths (`getOrCreateUnitInfo`), quirks included so the
/// unit IDs match its builds': a path's components are looked up by name alone, so two
/// groups of the same name under different parents share a unit.
#[derive(Default)]
struct ModuleUnits {
    by_name: Vec<(String, i32)>,
}

impl ModuleUnits {
    fn find(&self, name: &str) -> Option<i32> {
        self.by_name
            .iter()
            .find(|(known, _)| known == name)
            .map(|&(_, id)| id)
    }

    fn unit_for(&mut self, module: &str, units: &mut Vec<Unit>) -> i32 {
        if let Some(id) = self.find(module) {
            return id;
        }
        let mut id = 0;
        let mut names: Vec<&str> = module.trim_start_matches('/').split('/').collect();
        // `std::getline` gives no empty piece after a trailing separator.
        if names.last() == Some(&"") {
            names.pop();
        }
        for name in names {
            if let Some(existing) = self.find(name) {
                id = existing;
                continue;
            }
            let new_id = units.len() as i32;
            units.push(Unit {
                id: new_id,
                parent: id,
                name: name.to_string(),
                program_list: -1,
            });
            self.by_name.push((name.to_string(), new_id));
            id = new_id;
        }
        id
    }
}

#[cfg(test)]
impl Param {
    /// A plugin parameter from 0 to 1 at 0, for tests outside this module.
    pub(crate) fn for_test(id: u32) -> Self {
        let info = ParamInfo {
            id,
            name: "Test".into(),
            module: String::new(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
            flags: nova_plugin_api::ParamFlags::default(),
        };
        plugin_param(&info, 0, "Test".into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nova_plugin_api::{ParamFlags, PluginResult, PresetDescriptor};
    use std::ffi::CStr;

    /// The plugin's parameters, as a test lists them.
    pub(crate) struct Params(pub(crate) Vec<ParamInfo>);

    impl PluginParamsQuery for Params {
        fn count(&self) -> u32 {
            self.0.len() as u32
        }
        fn get_info(&self, index: u32) -> Option<ParamInfo> {
            self.0.get(index as usize).cloned()
        }
        fn get_value(&self, _id: u32) -> PluginResult<f64> {
            Ok(0.5)
        }
        fn value_to_text(&self, _id: u32, value: f64) -> PluginResult<String> {
            Ok(value.to_string())
        }
        fn text_to_value(&self, _id: u32, text: &str) -> PluginResult<f64> {
            text.parse()
                .map_err(|_| nova_plugin_api::PluginError::InvalidParameter)
        }
        fn short_name(&self, id: u32, _max: usize) -> Option<String> {
            (id == 2).then(|| "Cut".into())
        }
    }

    pub(crate) fn info(
        id: u32,
        name: &str,
        module: &str,
        min: f64,
        max: f64,
        stepped: bool,
    ) -> ParamInfo {
        ParamInfo {
            id,
            name: name.into(),
            module: module.into(),
            unit: String::new(),
            min_value: min,
            max_value: max,
            default_value: min,
            flags: ParamFlags {
                is_stepped: stepped,
                is_automatable: true,
                ..ParamFlags::default()
            },
        }
    }

    static PRESETS: [PresetDescriptor; 2] = [
        PresetDescriptor {
            plugin_id: c"p",
            load_key: c"a",
            name: c"Init",
            category: c"",
            description: c"",
            creator: c"",
            tags: &[],
        },
        PresetDescriptor {
            plugin_id: c"p",
            load_key: c"b",
            name: c"Bright",
            category: c"",
            description: c"",
            creator: c"",
            tags: &[],
        },
    ];

    fn preset_names() -> Vec<String> {
        PRESETS
            .iter()
            .map(|preset| preset.name.to_string_lossy().into_owned())
            .collect()
    }

    fn table(midi: bool, presets: bool) -> ParamTable {
        table_with_pages(midi, presets, Vec::new())
    }

    /// A table of `params` alone: no proxies, presets or pages.
    pub(crate) fn plain_table(params: &Params) -> ParamTable {
        ParamTable::build(&TableSources {
            params,
            midi_proxies: false,
            midi_channels: 1,
            presets: None,
            note_names: false,
            mpe: false,
            page_order: Vec::new(),
        })
    }

    fn table_with_pages(midi: bool, presets: bool, page_order: Vec<u32>) -> ParamTable {
        let params = Params(vec![
            info(0xb0_0001, "Clash", "", 0.0, 1.0, false),
            info(2, "Cutoff", "Filter/Env", 20.0, 20000.0, false),
            info(0x8000_0003, "Mode", "Env", 0.0, 3.0, true),
        ]);
        ParamTable::build(&TableSources {
            params: &params,
            midi_proxies: midi,
            midi_channels: 1,
            presets: presets.then(preset_names),
            note_names: false,
            mpe: false,
            page_order,
        })
    }

    #[test]
    fn plugin_parameters_keep_their_ids_names_and_steps() {
        let table = table(false, false);
        let mode = table.get(3).expect("top bit cleared");
        assert_eq!(mode.plugin_id, 0x8000_0003);
        assert_eq!(mode.step_count, 3);
        assert_eq!(mode.normalize(2.0), 2.0 / 3.0);
        // Stepped values reach the plugin unrounded, as through the wrapper.
        assert_eq!(mode.plain(0.5), 1.5);
        let cutoff = table.get(2).unwrap();
        assert_eq!(cutoff.short_title, "Cut");
        assert_eq!(table.get(0xb0_0001).unwrap().short_title, "Clash");
        assert!((cutoff.plain(cutoff.normalize(440.0)) - 440.0).abs() < 1e-9);
    }

    #[test]
    fn units_follow_the_wrapper_builds_module_paths() {
        let table = table(false, false);
        let names: Vec<_> = table
            .units()
            .iter()
            .map(|unit| (unit.id, unit.parent, unit.name.as_str()))
            .collect();
        // "Env" under "Filter" is reused for the top-level "Env" module: the wrapper
        // looked components up by name alone.
        assert_eq!(names, [(0, -1, "Root"), (1, 0, "Filter"), (2, 1, "Env")]);
        assert_eq!(table.get(2).unwrap().unit_id, 2);
        assert_eq!(table.get(3).unwrap().unit_id, 2);
    }

    #[test]
    fn midi_proxies_and_the_preset_selector_take_the_wrapper_builds_ids() {
        let table = table(true, true);
        // 0xb00001 is the plugin's, so the second proxy skips it.
        assert_eq!(table.midi_proxy(0, 0), Some(0xb0_0000));
        assert_eq!(table.midi_proxy(0, 1), Some(0xb0_0002));
        assert_eq!(table.midi_proxy(0, CONTROLLERS - 1), Some(0xb0_0082));
        let program_change = table.get(0xb0_0083).expect("the program change proxy");
        assert_eq!(
            program_change.flags & kIsProgramChange as i32,
            kIsProgramChange as i32
        );
        assert_eq!(table.midi_proxy(1, 0), None);
        assert_eq!(table.midi_unit(0), Some(3));
        let selector = table.selector().expect("presets");
        assert_eq!(selector.id, 0xc0_0000);
        assert_eq!(selector.step_count, 1);
        assert_eq!(table.units()[0].program_list, 0xc0_0000);
        assert_eq!(
            table
                .program_list(0xc0_0000)
                .and_then(|list| list.program_name(1)),
            Some("Bright".into())
        );
        assert_eq!(
            table
                .program_list(0xb0_0083)
                .and_then(|list| list.program_name(127)),
            Some("Program 128".into())
        );
        let pitch_bend = table.get(table.midi_proxy(0, PITCH_BEND as usize).unwrap());
        assert_eq!(pitch_bend.unwrap().plain(1.0), 16383.0);
        let _: &CStr = PRESETS[0].name;
    }

    #[test]
    fn sixteen_channels_append_proxies_without_moving_channel_ones() {
        let params = Params(vec![info(0xb0_0001, "Clash", "", 0.0, 1.0, false)]);
        let build = |channels| {
            ParamTable::build(&TableSources {
                params: &params,
                midi_proxies: true,
                midi_channels: channels,
                presets: Some(preset_names()),
                note_names: false,
                mpe: false,
                page_order: Vec::new(),
            })
        };
        let (one, sixteen) = (build(1), build(16));
        for controller in 0..CONTROLLERS {
            assert_eq!(
                one.midi_proxy(0, controller),
                sixteen.midi_proxy(0, controller)
            );
        }
        let last = sixteen.midi_proxy(15, CONTROLLERS - 1).unwrap();
        assert!(last < PRESET_SELECTOR_FIRST_ID, "{last:#x}");
        assert_eq!(sixteen.selector().unwrap().id, PRESET_SELECTOR_FIRST_ID);
        assert_eq!(
            sixteen.midi_channel_of_list(PRESET_SELECTOR_FIRST_ID as i32),
            None
        );
        let channel_16_list = sixteen
            .units()
            .iter()
            .find(|unit| unit.name == "MIDI Channel 16")
            .unwrap()
            .program_list;
        assert_eq!(sixteen.midi_channel_of_list(channel_16_list), Some(15));
    }

    #[test]
    fn remote_pages_come_first_without_changing_ids_or_units() {
        let table = table_with_pages(false, false, vec![0x8000_0003, 2]);
        let order: Vec<u32> = (0..table.len())
            .map(|index| table.at(index).unwrap().id)
            .collect();
        assert_eq!(order, [3, 2, 0xb0_0001]);
        // Units keep the numbering of the plugin's order.
        assert_eq!(table.get(2).unwrap().unit_id, 2);
        assert_eq!(table.units()[1].name, "Filter");
    }

    #[test]
    fn periodic_parameters_wrap_around_and_units_never_repeat_the_value_text() {
        let mut phase = info(4, "Phase", "", 0.0, 360.0, false);
        phase.flags.is_periodic = true;
        assert_ne!(
            plugin_param(&phase, 0, String::new()).flags & kIsWrapAround as i32,
            0
        );
        // The test plugin's text is a bare number: the unit goes in `units`.
        phase.unit = "deg".into();
        assert_eq!(units_text(&Params(Vec::new()), &phase), "deg");
        // Text that carries it (Nova's own "6.0 dB") keeps `units` empty.
        struct Carrying;
        impl PluginParamsQuery for Carrying {
            fn count(&self) -> u32 {
                0
            }
            fn get_info(&self, _index: u32) -> Option<ParamInfo> {
                None
            }
            fn get_value(&self, _id: u32) -> PluginResult<f64> {
                Ok(0.0)
            }
            fn value_to_text(&self, _id: u32, value: f64) -> PluginResult<String> {
                Ok(format!("{value:.1} dB"))
            }
            fn text_to_value(&self, _id: u32, _text: &str) -> PluginResult<f64> {
                Ok(0.0)
            }
        }
        let mut gain = info(5, "Gain", "", -60.0, 12.0, false);
        gain.unit = "dB".into();
        assert_eq!(units_text(&Carrying, &gain), "");
        gain.unit = "pan".into();
        assert_eq!(
            units_text(&Params(Vec::new()), &gain),
            "",
            "a kind, not a unit"
        );
    }

    #[test]
    fn meters_and_hidden_parameters_are_not_automatable() {
        let mut meter = info(9, "Meter", "", 0.0, 1.0, false);
        meter.flags.is_readonly = true;
        let param = plugin_param(&meter, 0, "Meter".into());
        assert_eq!(param.flags & kCanAutomate as i32, 0);
        assert_ne!(param.flags & kIsReadOnly as i32, 0);
        let mut hidden = info(10, "Hidden", "", 0.0, 1.0, false);
        hidden.flags.is_hidden = true;
        assert_eq!(
            plugin_param(&hidden, 0, String::new()).flags & kCanAutomate as i32,
            0
        );
        let proxy = table(true, false);
        let proxy = proxy.get(proxy.midi_proxy(0, 1).unwrap()).unwrap();
        assert_eq!(proxy.flags & kCanAutomate as i32, 0);
    }

    #[test]
    fn key_names_get_a_list_of_their_own_only_without_another() {
        let params = Params(Vec::new());
        let sources = |midi_proxies: bool, presets: bool| TableSources {
            params: &params,
            midi_proxies,
            midi_channels: 1,
            presets: presets.then(preset_names),
            note_names: true,
            mpe: false,
            page_order: Vec::new(),
        };
        let alone = ParamTable::build(&sources(false, false));
        assert_eq!(alone.units()[0].program_list, NOTE_LIST_ID);
        let list = alone.program_list(NOTE_LIST_ID).unwrap();
        assert_eq!((list.name(), list.count()), ("Notes", 1));
        assert_eq!(list.program_name(0).as_deref(), Some("Default"));
        assert_eq!(alone.midi_channel_of_list(NOTE_LIST_ID), None);
        assert!(alone.selector().is_none(), "selected by no parameter");
        for (midi, presets) in [(true, false), (false, true)] {
            let table = ParamTable::build(&sources(midi, presets));
            assert!(table.program_list(NOTE_LIST_ID).is_none());
        }
    }
}
