//! What is fixed for a plugin type and the format it was loaded as: the `Dsp`'s static
//! functions and constants, known before the first instance exists.

use crate::data::{Data, DataMap};
use crate::plugin_dsp::{Dsp, Message, ParamState, ResponseCurveFn};

pub(crate) struct PluginConstants {
    /// `Dsp::prepare_data`.
    pub(crate) prepare: fn(&DataMap, Option<f64>) -> Option<Data>,
    /// `Dsp::run_task`.
    pub(crate) run_task: fn(Message, f64) -> Option<Data>,
    /// `Dsp::migrate_state`, for sessions and user preset files.
    pub(crate) migrate:
        fn(u32, &mut serde_json::Value) -> Result<(), nova_params::state::MigrationError>,
    /// `Dsp::param_text` and `Dsp::parse_param`, for `custom_text` parameters.
    pub(crate) text: fn(usize, f64, &ParamState<'_>) -> Option<String>,
    pub(crate) parse: fn(usize, &str) -> Option<f64>,
    /// `Dsp::param_name`.
    pub(crate) name: fn(usize, &ParamState<'_>) -> Option<String>,
    /// `Dsp::response_curve`.
    pub(crate) response_curve: ResponseCurveFn,
    /// The precision of `Dsp::Sample`: f64 DSPs offer the host 64-bit buffers.
    pub(crate) precision: crate::Precision,
    /// `Dsp::HARD_REALTIME`, for the host's render extension.
    pub(crate) hard_realtime: bool,
    /// `Dsp::COMPRESS_STATE`: the host's chunk is compressed.
    pub(crate) compress_state: bool,
    pub(crate) plugin_format: crate::PluginFormat,
}

impl PluginConstants {
    /// `D`'s functions and constants, for an instance loaded as `plugin_format`.
    pub(crate) fn of<D: Dsp>(plugin_format: crate::PluginFormat) -> Self {
        Self {
            prepare: D::prepare_data,
            run_task: D::run_task,
            migrate: D::migrate_state,
            text: D::param_text,
            parse: D::parse_param,
            name: D::param_name,
            response_curve: D::response_curve,
            precision: <D::Sample as crate::Sample>::PRECISION,
            hard_realtime: D::HARD_REALTIME,
            compress_state: D::COMPRESS_STATE,
            plugin_format,
        }
    }

    /// A plugin with no hooks: f32, CLAP, nothing prepared, no migrations.
    #[cfg(any(test, all(feature = "testing", feature = "native-editor")))]
    pub(crate) fn inert() -> Self {
        Self {
            prepare: |_, _| None,
            run_task: |_, _| None,
            migrate: |_, _| Ok(()),
            text: |_, _, _| None,
            parse: |_, _| None,
            name: |_, _| None,
            response_curve: |_, _, _, _| false,
            precision: crate::Precision::F32,
            hard_realtime: false,
            compress_state: false,
            plugin_format: crate::PluginFormat::Clap,
        }
    }
}
