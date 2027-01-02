//! The test plugin's parameter lists.

use nova_plugin_api::{PluginError, PluginParamsQuery, PluginResult};

pub(in crate::abi) struct NoParams;

impl PluginParamsQuery for NoParams {
    fn count(&self) -> u32 {
        0
    }

    fn get_info(&self, _index: u32) -> Option<nova_plugin_api::ParamInfo> {
        None
    }

    fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }

    fn value_to_text(&self, _param_id: u32, _value: f64) -> PluginResult<String> {
        Err(PluginError::InvalidParameter)
    }

    fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }
}

/// Two parameters: [`TwoParams::PLAIN`], and [`TwoParams::RESERVED_BY_VST3`], whose ID
/// lies in the range VST3 keeps for the host. Each reads as [`TwoParams::value`].
pub(in crate::abi) struct TwoParams;

impl TwoParams {
    pub(in crate::abi) const PLAIN: u32 = 1;
    pub(in crate::abi) const RESERVED_BY_VST3: u32 = 0x8000_0001;
    const IDS: [u32; 2] = [Self::PLAIN, Self::RESERVED_BY_VST3];

    pub(in crate::abi) fn value(param_id: u32) -> f64 {
        f64::from(param_id & 0xff) / 4.0
    }
}

impl PluginParamsQuery for TwoParams {
    fn count(&self) -> u32 {
        Self::IDS.len() as u32
    }

    fn get_info(&self, index: u32) -> Option<nova_plugin_api::ParamInfo> {
        let id = *Self::IDS.get(index as usize)?;
        Some(nova_plugin_api::ParamInfo {
            id,
            name: format!("Param {index}"),
            module: String::new(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
            flags: nova_plugin_api::ParamFlags::default(),
        })
    }

    fn get_value(&self, param_id: u32) -> PluginResult<f64> {
        if Self::IDS.contains(&param_id) {
            Ok(Self::value(param_id))
        } else {
            Err(PluginError::InvalidParameter)
        }
    }

    fn value_to_text(&self, _param_id: u32, _value: f64) -> PluginResult<String> {
        Err(PluginError::InvalidParameter)
    }

    fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }
}

/// No parameters but a gain-reduction meter reading [`Metered::GAIN_DB`], and response
/// curves: an EQ curve of `x / 1000` dB and a gain-reduction curve of `x / 2` dB.
pub(in crate::abi) struct Metered;

impl Metered {
    pub(in crate::abi) const GAIN_DB: f64 = -4.5;
}

impl PluginParamsQuery for Metered {
    fn count(&self) -> u32 {
        0
    }

    fn get_info(&self, _index: u32) -> Option<nova_plugin_api::ParamInfo> {
        None
    }

    fn get_value(&self, _param_id: u32) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }

    fn value_to_text(&self, _param_id: u32, _value: f64) -> PluginResult<String> {
        Err(PluginError::InvalidParameter)
    }

    fn text_to_value(&self, _param_id: u32, _text: &str) -> PluginResult<f64> {
        Err(PluginError::InvalidParameter)
    }

    fn gain_adjustment_db(&self) -> Option<f64> {
        Some(Self::GAIN_DB)
    }

    fn response_curve(&self, kind: u32, x: &[f32], y: &mut [f32]) -> bool {
        let scale = match kind {
            0 => 1000.0,
            2 => 2.0,
            _ => return false,
        };
        for (y, x) in y.iter_mut().zip(x) {
            *y = x / scale;
        }
        true
    }
}
