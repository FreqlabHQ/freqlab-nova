//! The plug-in's parameters as AAX sees them: string IDs, values normalized to 0..1, step
//! counts, names of a length, and the master bypass.
//!
//! IDs are the core's parameter ID as eight lowercase hex digits, except the master
//! bypass, which has the SDK's default master bypass ID whether it is the plug-in's own
//! bypass parameter or the backend's. Sessions and automation saved by the wrapper
//! backend's AAX builds name parameters this way, so it must not change. Hidden
//! parameters and the read-only parameters the host draws as meters are not AAX
//! parameters. A plug-in without a bypass parameter gets one of the backend's, which
//! bypasses the main bus in the algorithm.

use std::ffi::{CStr, c_char};
use std::sync::atomic::{AtomicU64, Ordering};

use nova_plugin_api::{ParamInfo, PluginParamsQuery};

use crate::sys::{
    AAX_ERROR_INVALID_PARAMETER_ID, AAX_ERROR_NULL_ARGUMENT, AAX_Result, cDefaultMasterBypassID,
};

/// The longest name a host asks for; `GetParameterName` answers with this.
pub(crate) const FULL_NAME_LENGTH: usize = 31;

/// A parameter ID the host passes, as text: null is a missing argument, and an ID that
/// isn't UTF-8 names no parameter (Nova's IDs are ASCII).
///
/// # Safety
///
/// `id` is null or a NUL-terminated string valid for `'a`.
pub(crate) unsafe fn host_id<'a>(id: *const c_char) -> Result<&'a str, AAX_Result> {
    if id.is_null() {
        return Err(AAX_ERROR_NULL_ARGUMENT);
    }
    // SAFETY: not null, so NUL-terminated and valid for `'a` (the caller's guarantee).
    unsafe { CStr::from_ptr(id) }
        .to_str()
        .map_err(|_| AAX_ERROR_INVALID_PARAMETER_ID)
}

pub(crate) struct Param {
    /// The core's ID; `None` for the backend's bypass.
    pub(crate) core_id: Option<u32>,
    pub(crate) aax_id: String,
    pub(crate) info: Option<ParamInfo>,
    /// The normalized value AAX last set or was told, as `f64` bits.
    value: AtomicU64,
    /// A default the host set for this instance (`SetParameterDefaultNormalizedValue`),
    /// normalized, as `f64` bits; [`NO_DEFAULT`] for the plug-in's own.
    default: AtomicU64,
}

/// No default set: not the bits of any value in 0..=1.
const NO_DEFAULT: u64 = u64::MAX;

impl Param {
    pub(crate) fn normalized(&self) -> f64 {
        f64::from_bits(self.value.load(Ordering::Acquire))
    }

    pub(crate) fn store(&self, normalized: f64) {
        self.value.store(normalized.to_bits(), Ordering::Release);
    }

    pub(crate) fn is_bypass(&self) -> bool {
        self.info.as_ref().is_none_or(|info| info.flags.is_bypass)
    }

    pub(crate) fn is_automatable(&self) -> bool {
        self.info
            .as_ref()
            .is_none_or(|info| info.flags.is_automatable && !info.flags.is_readonly)
    }

    pub(crate) fn is_stepped(&self) -> bool {
        self.info.as_ref().is_none_or(|info| info.flags.is_stepped)
    }

    /// The core's value for an AAX normalized one (stepped values snap).
    pub(crate) fn to_plain(&self, normalized: f64) -> f64 {
        let Some(info) = &self.info else {
            return if normalized >= 0.5 { 1.0 } else { 0.0 };
        };
        to_plain(info, normalized)
    }

    pub(crate) fn to_normalized(&self, plain: f64) -> f64 {
        let Some(info) = &self.info else {
            return plain.clamp(0.0, 1.0);
        };
        to_normalized(info, plain)
    }

    pub(crate) fn steps(&self) -> i32 {
        match &self.info {
            None => 2,
            Some(info) if info.flags.is_stepped => {
                let steps = info.max_value.floor() - info.min_value.ceil() + 1.0;
                steps.clamp(1.0, f64::from(crate::quirks::MAX_STEPS)) as i32
            }
            Some(_) => crate::quirks::MAX_STEPS,
        }
    }

    /// The default: one the host set for this instance, else the plug-in's.
    pub(crate) fn default_normalized(&self) -> f64 {
        let set = self.default.load(Ordering::Acquire);
        if set != NO_DEFAULT {
            return f64::from_bits(set);
        }
        self.info
            .as_ref()
            .map_or(0.0, |info| to_normalized(info, info.default_value))
    }

    /// Makes `normalized` this instance's default, kept in range and snapped to a step as
    /// the SDK's parameters keep theirs (through the value it stands for).
    pub(crate) fn set_default_normalized(&self, normalized: f64) {
        let kept = self.to_normalized(self.to_plain(normalized.clamp(0.0, 1.0)));
        self.default.store(kept.to_bits(), Ordering::Release);
    }

    /// The parameter's name for a control `max_chars` long: the plug-in's own short names
    /// when one fits, else the name cut to length.
    pub(crate) fn name(&self, params: &dyn PluginParamsQuery, max_chars: usize) -> String {
        let Some(info) = &self.info else {
            return if max_chars >= 6 { "Bypass" } else { "Byp" }.to_string();
        };
        let full = if info.module.is_empty() {
            info.name.clone()
        } else {
            format!("{}/{}", info.module.trim_start_matches('/'), info.name)
        };
        if full.chars().count() <= max_chars {
            return full;
        }
        if let Some(short) = params.short_name(info.id, max_chars) {
            return short;
        }
        info.name.chars().take(max_chars).collect()
    }
}

pub(crate) fn to_plain(info: &ParamInfo, normalized: f64) -> f64 {
    let range = info.max_value - info.min_value;
    let mut value = info.min_value + normalized.clamp(0.0, 1.0) * range;
    if info.flags.is_stepped {
        value = value.round();
    }
    value.clamp(info.min_value, info.max_value)
}

pub(crate) fn to_normalized(info: &ParamInfo, plain: f64) -> f64 {
    let range = info.max_value - info.min_value;
    if range <= 0.0 {
        return 0.0;
    }
    let plain = if info.flags.is_stepped {
        plain.round()
    } else {
        plain
    };
    ((plain - info.min_value) / range).clamp(0.0, 1.0)
}

pub(crate) struct ParamTable {
    params: Vec<Param>,
    /// Index of the master bypass in `params`.
    bypass: usize,
}

impl ParamTable {
    /// The AAX parameters of `params`, leaving out hidden ones and `meters` (core IDs).
    pub(crate) fn build(params: &dyn PluginParamsQuery, meters: &[u32]) -> Self {
        let mut table: Vec<Param> = (0..params.count())
            .filter_map(|index| params.get_info(index))
            .filter(|info| !info.flags.is_hidden && !meters.contains(&info.id))
            .map(|info| {
                let value = params.get_value(info.id).unwrap_or(info.default_value);
                Param {
                    core_id: Some(info.id),
                    aax_id: format!("{:08x}", info.id),
                    value: AtomicU64::new(to_normalized(&info, value).to_bits()),
                    default: AtomicU64::new(NO_DEFAULT),
                    info: Some(info),
                }
            })
            .collect();
        let bypass = match table.iter().position(Param::is_bypass) {
            Some(index) => {
                table[index].aax_id = cDefaultMasterBypassID.to_string();
                index
            }
            None => {
                table.push(Param {
                    core_id: None,
                    aax_id: cDefaultMasterBypassID.to_string(),
                    info: None,
                    value: AtomicU64::new(0.0f64.to_bits()),
                    default: AtomicU64::new(NO_DEFAULT),
                });
                table.len() - 1
            }
        };
        Self {
            params: table,
            bypass,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.params.len()
    }

    pub(crate) fn get(&self, index: usize) -> Option<&Param> {
        self.params.get(index)
    }

    pub(crate) fn by_aax_id(&self, id: &str) -> Option<&Param> {
        self.params.iter().find(|param| param.aax_id == id)
    }

    /// The parameter a host's ID names, or the result that says why there is none.
    ///
    /// # Safety
    ///
    /// As [`host_id`].
    pub(crate) unsafe fn by_host_id(&self, id: *const c_char) -> Result<&Param, AAX_Result> {
        // SAFETY: the caller's guarantee.
        let id = unsafe { host_id(id) }?;
        self.by_aax_id(id).ok_or(AAX_ERROR_INVALID_PARAMETER_ID)
    }

    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.params.iter().position(|param| param.aax_id == id)
    }

    pub(crate) fn by_core_id(&self, id: u32) -> Option<&Param> {
        self.params.iter().find(|param| param.core_id == Some(id))
    }

    pub(crate) fn bypass(&self) -> &Param {
        &self.params[self.bypass]
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Param> {
        self.params.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::{ParamFlags, PluginResult};

    struct Params(Vec<ParamInfo>);

    impl PluginParamsQuery for Params {
        fn count(&self) -> u32 {
            self.0.len() as u32
        }

        fn get_info(&self, index: u32) -> Option<ParamInfo> {
            self.0.get(index as usize).cloned()
        }

        fn get_value(&self, param_id: u32) -> PluginResult<f64> {
            Ok(self
                .get_info_by_id(param_id)
                .map_or(0.0, |info| info.default_value))
        }

        fn value_to_text(&self, _param_id: u32, value: f64) -> PluginResult<String> {
            Ok(value.to_string())
        }

        fn text_to_value(&self, _param_id: u32, text: &str) -> PluginResult<f64> {
            text.parse()
                .map_err(|_| nova_plugin_api::PluginError::InvalidParameter)
        }
    }

    fn info(id: u32, name: &str, flags: ParamFlags, range: (f64, f64)) -> ParamInfo {
        ParamInfo {
            id,
            name: name.into(),
            module: String::new(),
            unit: String::new(),
            min_value: range.0,
            max_value: range.1,
            default_value: range.0,
            flags,
        }
    }

    #[test]
    fn ids_values_and_the_backend_bypass() {
        let automatable = ParamFlags {
            is_automatable: true,
            ..ParamFlags::default()
        };
        let params = Params(vec![
            info(0x1234_abcd, "Gain", automatable, (-60.0, 12.0)),
            info(
                7,
                "Mode",
                ParamFlags {
                    is_stepped: true,
                    ..automatable
                },
                (0.0, 3.0),
            ),
            info(
                8,
                "Hidden",
                ParamFlags {
                    is_hidden: true,
                    ..automatable
                },
                (0.0, 1.0),
            ),
            info(
                9,
                "Reduction",
                ParamFlags {
                    is_readonly: true,
                    ..automatable
                },
                (0.0, 1.0),
            ),
        ]);
        let table = ParamTable::build(&params, &[9]);
        assert_eq!(table.len(), 3);
        let gain = table.by_aax_id("1234abcd").unwrap();
        assert!((gain.to_plain(0.5) - -24.0).abs() < 1e-9);
        assert!((gain.to_normalized(12.0) - 1.0).abs() < 1e-12);
        assert_eq!(gain.steps(), crate::quirks::MAX_STEPS);
        let mode = table.by_core_id(7).unwrap();
        assert_eq!(mode.steps(), 4);
        assert_eq!(mode.to_plain(0.4), 1.0);
        assert!(table.by_core_id(8).is_none());
        assert!(table.by_core_id(9).is_none());
        assert_eq!(table.bypass().aax_id, cDefaultMasterBypassID);
        assert_eq!(table.bypass().name(&params, 4), "Byp");
    }

    #[test]
    fn a_stepped_range_reports_at_most_the_validators_limit() {
        let stepped = ParamFlags {
            is_automatable: true,
            is_stepped: true,
            ..ParamFlags::default()
        };
        let params = Params(vec![
            info(1, "Wide", stepped, (0.0, 10_000.0)),
            info(2, "Edge", stepped, (1.0, 2048.0)),
            info(3, "Over", stepped, (0.0, 2048.0)),
        ]);
        let table = ParamTable::build(&params, &[]);
        let steps = |id| table.by_core_id(id).unwrap().steps();
        assert_eq!(steps(1), crate::quirks::MAX_STEPS);
        assert_eq!(steps(2), 2048);
        assert_eq!(steps(3), 2048, "2049 steps fail the Validator");
    }

    #[test]
    fn a_host_id_is_missing_unreadable_or_text() {
        // SAFETY: null, and NUL-terminated literals.
        unsafe {
            assert_eq!(host_id(std::ptr::null()), Err(AAX_ERROR_NULL_ARGUMENT));
            assert_eq!(
                host_id(c"\xFF\xFE".as_ptr()),
                Err(AAX_ERROR_INVALID_PARAMETER_ID)
            );
            assert_eq!(host_id(c"0000002a".as_ptr()), Ok("0000002a"));
        }
    }

    #[test]
    fn a_plugin_bypass_is_the_master_bypass() {
        let flags = ParamFlags {
            is_automatable: true,
            is_bypass: true,
            is_stepped: true,
            ..ParamFlags::default()
        };
        let table = ParamTable::build(&Params(vec![info(3, "Bypass", flags, (0.0, 1.0))]), &[]);
        assert_eq!(table.len(), 1);
        assert_eq!(table.bypass().core_id, Some(3));
        assert_eq!(
            table.bypass().aax_id,
            cDefaultMasterBypassID,
            "the ID the wrapper backend's sessions hold, not the parameter's own"
        );
        assert!(table.by_aax_id("00000003").is_none());
    }

    #[test]
    fn names_are_cut_to_the_length_asked() {
        let params = Params(vec![info(
            1,
            "Threshold",
            ParamFlags::default(),
            (0.0, 1.0),
        )]);
        let table = ParamTable::build(&params, &[]);
        let param = table.by_core_id(1).unwrap();
        assert_eq!(param.name(&params, 31), "Threshold");
        assert_eq!(param.name(&params, 4), "Thre");
    }

    #[test]
    fn a_default_the_host_sets_is_this_instances_kept_in_range_and_on_a_step() {
        let stepped = ParamFlags {
            is_automatable: true,
            is_stepped: true,
            ..ParamFlags::default()
        };
        let params = Params(vec![
            info(1, "Gain", ParamFlags::default(), (-60.0, 12.0)),
            info(2, "Mode", stepped, (0.0, 3.0)),
        ]);
        let table = ParamTable::build(&params, &[]);
        let gain = table.by_core_id(1).unwrap();
        assert_eq!(gain.default_normalized(), 0.0, "the plug-in's");
        gain.set_default_normalized(0.5);
        assert!((gain.default_normalized() - 0.5).abs() < 1e-12);
        gain.set_default_normalized(1.5);
        assert!((gain.default_normalized() - 1.0).abs() < 1e-12);
        let mode = table.by_core_id(2).unwrap();
        mode.set_default_normalized(0.4);
        assert!(
            (mode.default_normalized() - 1.0 / 3.0).abs() < 1e-12,
            "step 1"
        );
        let other = ParamTable::build(&params, &[]);
        assert_eq!(
            other.by_core_id(1).unwrap().default_normalized(),
            0.0,
            "one instance's"
        );
    }
}
