//! The rack's parameters (from plugin.toml): the Macro, bypass, and read-only reports.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova::plugin::params::{ParamKind, ParamSpec};
use nova::plugin_api::{ParamFlags, ParamInfo, PluginError, PluginParamsQuery, PluginResult};

use crate::nova_generated::{PARAMS, param};
use crate::rack::{Shared, status};

pub(crate) struct RackParams(pub(crate) Arc<Shared>);

/// A status code's text when it isn't the current status (whose text says why).
fn status_label(code: u32) -> &'static str {
    match code {
        status::OK => "ok",
        status::NO_CHILD => "no plugin loaded",
        status::FAILED => "the plugin failed to load",
        _ => "refused: the rack would contain itself",
    }
}

impl RackParams {
    fn status(&self) -> (u32, String) {
        let text = self
            .0
            .status_text
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        (self.0.status.load(Ordering::Acquire), text)
    }
}

fn spec(id: u32) -> PluginResult<&'static ParamSpec> {
    PARAMS
        .iter()
        .find(|spec| spec.id == id)
        .ok_or(PluginError::InvalidParameter)
}

impl PluginParamsQuery for RackParams {
    fn count(&self) -> u32 {
        PARAMS.len() as u32
    }

    fn get_info(&self, index: u32) -> Option<ParamInfo> {
        let spec = PARAMS.get(index as usize)?;
        let stepped = matches!(
            spec.kind,
            ParamKind::Int | ParamKind::Bool | ParamKind::Choice
        );
        Some(ParamInfo {
            id: spec.id,
            name: spec.name.into(),
            module: spec.group.into(),
            unit: spec.unit.into(),
            min_value: spec.min,
            max_value: spec.max,
            default_value: spec.default,
            flags: ParamFlags {
                is_stepped: stepped,
                is_hidden: spec.hidden,
                is_readonly: spec.readonly,
                is_bypass: spec.bypass,
                is_automatable: spec.automatable && !spec.readonly,
                ..ParamFlags::default()
            },
        })
    }

    fn get_value(&self, param_id: u32) -> PluginResult<f64> {
        let shared = &self.0;
        Ok(match param_id {
            param::MACRO => shared.macro_value.get(),
            param::BYPASS => f64::from(u8::from(shared.bypass.load(Ordering::Acquire))),
            param::CHILD_LATENCY => f64::from(shared.child_latency.load(Ordering::Acquire)),
            param::MONITOR => shared.monitor.get(),
            param::THREAD_VIOLATIONS => f64::from(shared.violations.load(Ordering::Acquire)),
            param::STATUS => f64::from(shared.status.load(Ordering::Acquire)),
            _ => return Err(PluginError::InvalidParameter),
        })
    }

    fn value_to_text(&self, param_id: u32, value: f64) -> PluginResult<String> {
        let spec = spec(param_id)?;
        if param_id == param::STATUS {
            // The reason, not the code, is what a host shows: the current status's own
            // text, or the code's label. A function of the code alone, so text and value
            // convert back and forth (clap-validator's param-conversions).
            let code = value.round().clamp(spec.min, spec.max) as u32;
            let (current, text) = self.status();
            return Ok(if code == current {
                text
            } else {
                status_label(code).to_owned()
            });
        }
        let text = match spec.kind {
            ParamKind::Bool => (if value >= 0.5 { "On" } else { "Off" }).to_owned(),
            ParamKind::Int | ParamKind::Choice => format!("{}", value.round()),
            ParamKind::Float => format!("{value:.3}"),
        };
        Ok(if spec.unit.is_empty() {
            text
        } else {
            format!("{text} {}", spec.unit)
        })
    }

    fn text_to_value(&self, param_id: u32, text: &str) -> PluginResult<f64> {
        let spec = spec(param_id)?;
        let text = text.trim();
        if param_id == param::STATUS {
            let (current, current_text) = self.status();
            if text == current_text {
                return Ok(f64::from(current));
            }
            if let Some(code) = (status::OK..=status::RECURSION).find(|&c| status_label(c) == text)
            {
                return Ok(f64::from(code));
            }
        }
        let number = text.strip_suffix(spec.unit).unwrap_or(text).trim();
        let value = match number.to_ascii_lowercase().as_str() {
            "on" => 1.0,
            "off" => 0.0,
            other => other
                .parse::<f64>()
                .map_err(|_| PluginError::InvalidParameter)?,
        };
        Ok(value.clamp(spec.min, spec.max))
    }
}
