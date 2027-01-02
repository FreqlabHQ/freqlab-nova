//! An LV2 instance's parameters: its control input ports (the port index is the ID) and
//! its patch parameters.

use std::sync::atomic::Ordering;

use super::{Lv2Instance, initial, is_parameter, range, stepped};
use crate::error::HostError;
use crate::lv2::units::{self, Values};
use crate::lv2::world;
use crate::params::ParamInfo;

/// `CLAP_PARAM_IS_STEPPED`, `CLAP_PARAM_IS_HIDDEN`, `CLAP_PARAM_IS_AUTOMATABLE`,
/// `CLAP_PARAM_IS_ENUM`.
const STEPPED: u32 = 1 << 0;
const HIDDEN: u32 = 1 << 2;
const AUTOMATABLE: u32 = 1 << 5;
const ENUM: u32 = 1 << 16;

impl Lv2Instance {
    /// The control input ports, as parameters (the port index is the ID).
    pub fn params(&self) -> Vec<ParamInfo> {
        self.plugin
            .ports
            .iter()
            .filter(|port| is_parameter(port))
            .map(|port| {
                let rate = self.made_for.0;
                let (min, max) = range(port, rate);
                let mut flags = 0;
                if stepped(port) {
                    flags |= STEPPED;
                }
                if port.enumeration {
                    flags |= ENUM;
                }
                if port.hidden {
                    flags |= HIDDEN;
                }
                if !port.not_automatic {
                    flags |= AUTOMATABLE;
                }
                ParamInfo {
                    id: port.index,
                    name: port.name.clone(),
                    module: port.group.clone().unwrap_or_default(),
                    min: f64::from(min),
                    max: f64::from(max),
                    default: f64::from(initial(port, rate)),
                    flags,
                }
            })
            .chain(self.patch.infos())
            .collect()
    }

    /// A parameter's value (`None` for a port that isn't one).
    pub fn param_value(&self, id: u32) -> Option<f64> {
        if self.patch.has(id) {
            return self.patch.value(id);
        }
        self.parameter(id)?;
        self.shared.value(id).map(f64::from)
    }

    /// A parameter's value as text: the label of a value it names, or the number with its
    /// unit (`None` with neither).
    pub fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        if self.patch.has(id) {
            return self.patch.text(id, value);
        }
        units::text(Values::of_port(self.parameter(id)?), value as f32)
    }

    /// The value `text` names for a parameter: a label it gives a value, or a number with
    /// or without its unit (LV2 plugins don't parse text themselves).
    pub fn text_to_param(&self, id: u32, text: &str) -> Option<f64> {
        if self.patch.has(id) {
            return self.patch.value_of_text(id, text);
        }
        units::value(Values::of_port(self.parameter(id)?), text).map(f64::from)
    }

    pub(super) fn parameter(&self, id: u32) -> Option<&world::Port> {
        self.plugin
            .ports
            .iter()
            .find(|port| port.index == id && is_parameter(port))
    }

    /// Sets a parameter: at the running instance's next block, or at once while inactive.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a port that isn't a parameter or a value that
    /// isn't a number; [`HostError::Refused`] for a patch parameter the plugin only
    /// reports, or when the plugin's message queue is full.
    pub fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        if !value.is_finite() {
            return Err(HostError::InvalidArgument(format!("{value} for port {id}")));
        }
        if self.patch.has(id) {
            let message = self
                .patch
                .set(id, value)
                .ok_or(HostError::Refused("a parameter the plugin only reports"))?;
            return self.send(message);
        }
        let port = self
            .parameter(id)
            .ok_or_else(|| HostError::InvalidArgument(format!("no parameter {id}")))?;
        let (min, max) = range(port, self.made_for.0);
        let mut value = (value as f32).clamp(min, max);
        if stepped(port) {
            value = value.round();
        }
        if let Some(slot) = self.shared.values.get(id as usize) {
            slot.store(value.to_bits(), Ordering::Release);
        }
        self.apply(id, value);
        Ok(())
    }
}
