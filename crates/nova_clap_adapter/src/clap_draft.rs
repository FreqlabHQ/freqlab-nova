//! The Rust mirror of the draft CLAP extensions clap-sys doesn't define
//! (`vendor/clap_wrapper_builder/clap/include/clap/ext/draft/`). Hosts look these up by
//! the exact IDs below; the tests hold the mirror to the vendored headers.

use std::ffi::CStr;

use clap_sys::plugin::clap_plugin;

// `gain-adjustment-metering.h`

pub(crate) const CLAP_EXT_GAIN_ADJUSTMENT_METERING: &CStr = c"clap.gain-adjustment-metering/0";

/// `clap_plugin_gain_adjustment_metering_t`: `get` is the gain adjustment in dB, negative
/// for reduction. `[audio-thread]`
#[repr(C)]
pub(crate) struct ClapPluginGainAdjustmentMetering {
    pub(crate) get: Option<unsafe extern "C" fn(plugin: *const clap_plugin) -> f64>,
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
        assert!(metering.contains("double(CLAP_ABI *get)(const clap_plugin_t *plugin);"));
    }
}
