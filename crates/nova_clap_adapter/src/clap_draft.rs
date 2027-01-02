//! The Rust mirror of the draft CLAP extensions clap-sys doesn't define
//! (`vendor/clap_wrapper_builder/clap/include/clap/ext/draft/`). Hosts look these up by
//! the exact IDs below; the tests hold the mirror to the vendored headers.

use std::ffi::{CStr, c_char};

use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;

// `gain-adjustment-metering.h`

pub(crate) const CLAP_EXT_GAIN_ADJUSTMENT_METERING: &CStr = c"clap.gain-adjustment-metering/0";

/// `clap_plugin_gain_adjustment_metering_t`: `get` is the gain adjustment in dB, negative
/// for reduction. `[audio-thread]`
#[repr(C)]
pub(crate) struct ClapPluginGainAdjustmentMetering {
    pub(crate) get: Option<unsafe extern "C" fn(plugin: *const clap_plugin) -> f64>,
}

// `mini-curve-display.h`

pub(crate) const CLAP_EXT_MINI_CURVE_DISPLAY: &CStr = c"clap.mini-curve-display/3";

pub(crate) const CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_UNSPECIFIED: u32 = 0;
pub(crate) const CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE: u32 = 1;
pub(crate) const CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_TRANSFER_CURVE: u32 = 3;

/// `clap_mini_curve_display_curve_hints_t`: the axes' ranges.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ClapMiniCurveDisplayCurveHints {
    pub(crate) x_min: f64,
    pub(crate) x_max: f64,
    pub(crate) y_min: f64,
    pub(crate) y_max: f64,
}

/// `clap_mini_curve_display_curve_data_t`: one curve's kind and the host's buffer for its
/// points (0 and `u16::MAX` aren't drawn; 1 is the bottom, `u16::MAX - 1` the top).
#[repr(C)]
pub(crate) struct ClapMiniCurveDisplayCurveData {
    pub(crate) curve_kind: i32,
    pub(crate) values: *mut u16,
    pub(crate) values_count: u32,
}

/// `clap_plugin_mini_curve_display_t`. Every callback is `[main-thread]`.
#[repr(C)]
pub(crate) struct ClapPluginMiniCurveDisplay {
    pub(crate) get_curve_count: Option<unsafe extern "C" fn(plugin: *const clap_plugin) -> u32>,
    pub(crate) render: Option<
        unsafe extern "C" fn(
            plugin: *const clap_plugin,
            curves: *mut ClapMiniCurveDisplayCurveData,
            curves_size: u32,
        ) -> u32,
    >,
    pub(crate) set_observed:
        Option<unsafe extern "C" fn(plugin: *const clap_plugin, is_observed: bool)>,
    pub(crate) get_axis_name: Option<
        unsafe extern "C" fn(
            plugin: *const clap_plugin,
            curve_index: u32,
            x_name: *mut c_char,
            y_name: *mut c_char,
            name_capacity: u32,
        ) -> bool,
    >,
}

/// `clap_host_mini_curve_display_t`. Every callback is `[main-thread]`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ClapHostMiniCurveDisplay {
    pub(crate) get_hints: Option<
        unsafe extern "C" fn(
            host: *const clap_host,
            kind: u32,
            hints: *mut ClapMiniCurveDisplayCurveHints,
        ) -> bool,
    >,
    pub(crate) set_dynamic: Option<unsafe extern "C" fn(host: *const clap_host, is_dynamic: bool)>,
    pub(crate) changed: Option<unsafe extern "C" fn(host: *const clap_host, flags: u32)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c_header::declarations;

    macro_rules! header {
        ($name:literal) => {
            declarations(include_str!(concat!(
                "../../../vendor/clap_wrapper_builder/clap/include/clap/ext/draft/",
                $name
            )))
        };
    }

    fn id(declarations: &str, name: &str) -> String {
        let marker = format!("static CLAP_CONSTEXPR const char {name}[] = \"");
        let (_, rest) = declarations
            .split_once(&marker)
            .unwrap_or_else(|| panic!("no {name}"));
        rest.split_once('"').expect("a closing quote").0.to_owned()
    }

    #[test]
    fn the_ids_are_the_headers() {
        let metering = header!("gain-adjustment-metering.h");
        assert_eq!(
            id(&metering, "CLAP_EXT_GAIN_ADJUSTMENT_METERING"),
            CLAP_EXT_GAIN_ADJUSTMENT_METERING.to_str().unwrap()
        );
        let curves = header!("mini-curve-display.h");
        assert_eq!(
            id(&curves, "CLAP_EXT_MINI_CURVE_DISPLAY"),
            CLAP_EXT_MINI_CURVE_DISPLAY.to_str().unwrap()
        );
        for (name, value) in [
            (
                "UNSPECIFIED",
                CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_UNSPECIFIED,
            ),
            (
                "GAIN_RESPONSE",
                CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE,
            ),
            (
                "TRANSFER_CURVE",
                CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_TRANSFER_CURVE,
            ),
        ] {
            let declaration = format!("CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_{name} = {value},");
            assert!(curves.contains(&declaration), "{declaration}");
        }
    }

    #[test]
    fn the_callbacks_are_in_the_headers_order() {
        let order = |declarations: &str, names: &[&str]| {
            let at: Vec<usize> = names
                .iter()
                .map(|name| {
                    declarations
                        .find(&format!("(CLAP_ABI *{name})"))
                        .unwrap_or_else(|| panic!("no {name}"))
                })
                .collect();
            assert!(at.is_sorted(), "{names:?}");
        };
        order(&header!("gain-adjustment-metering.h"), &["get"]);
        let curves = header!("mini-curve-display.h");
        order(
            &curves,
            &["get_curve_count", "render", "set_observed", "get_axis_name"],
        );
        order(&curves, &["get_hints", "set_dynamic", "changed"]);
        assert!(curves.contains("int32_t curve_kind; uint16_t *values; uint32_t values_count;"));
        assert!(curves.contains("double x_min; double x_max; double y_min; double y_max;"));
    }
}
