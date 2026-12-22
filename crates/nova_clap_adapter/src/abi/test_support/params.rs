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
