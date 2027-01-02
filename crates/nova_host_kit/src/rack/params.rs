//! The rack's own parameters, bypass and the macros, as the host sees them.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::{ParamFlags, ParamInfo, PluginError, PluginParamsQuery, PluginResult};

use super::shared::Shared;
use crate::lock::lock;
use crate::macros::MACRO_DEFAULT;

/// The rack's parameters: bypass, then the macro bank.
pub(crate) struct RackParams(pub(crate) Arc<Shared>);

impl PluginParamsQuery for RackParams {
    fn count(&self) -> u32 {
        1 + self.0.macros.len() as u32
    }

    fn get_info(&self, index: u32) -> Option<ParamInfo> {
        let shared = &self.0;
        if index == 0 {
            return Some(ParamInfo {
                id: shared.spec.bypass_id,
                name: "Bypass".into(),
                module: String::new(),
                unit: String::new(),
                min_value: 0.0,
                max_value: 1.0,
                default_value: 0.0,
                flags: ParamFlags {
                    is_stepped: true,
                    is_bypass: true,
                    is_automatable: true,
                    ..ParamFlags::default()
                },
            });
        }
        let macro_index = index as usize - 1;
        let id = *shared.spec.macro_ids.get(macro_index)?;
        Some(ParamInfo {
            id,
            name: lock(&shared.names)
                .get(macro_index)
                .cloned()
                .unwrap_or_default(),
            module: "Macros".into(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: MACRO_DEFAULT,
            flags: ParamFlags {
                is_automatable: true,
                ..ParamFlags::default()
            },
        })
    }

    fn get_value(&self, param_id: u32) -> PluginResult<f64> {
        let shared = &self.0;
        if param_id == shared.spec.bypass_id {
            return Ok(f64::from(u8::from(shared.bypass.load(Ordering::Acquire))));
        }
        shared
            .macro_index(param_id)
            .map(|index| shared.macros[index].value.get())
            .ok_or(PluginError::InvalidParameter)
    }

    fn param_at_point(&self, x: i32, y: i32) -> Option<u32> {
        let shared = &self.0;
        shared
            .with_main(|main, _| {
                let open = main.editor.is_some();
                (open && main.bypass_box.is_some_and(|area| contains(area, x, y)))
                    .then_some(shared.spec.bypass_id)
            })
            .flatten()
    }

    fn value_to_text(&self, param_id: u32, value: f64) -> PluginResult<String> {
        if param_id == self.0.spec.bypass_id {
            return Ok(if value >= 0.5 { "On" } else { "Off" }.into());
        }
        let index = self
            .0
            .macro_index(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        Ok(macro_text(&self.0, index, value))
    }

    fn text_to_value(&self, param_id: u32, text: &str) -> PluginResult<f64> {
        let text = text.trim();
        if param_id == self.0.spec.bypass_id {
            return match text.to_ascii_lowercase().as_str() {
                "on" | "1" => Ok(1.0),
                "off" | "0" => Ok(0.0),
                _ => Err(PluginError::InvalidParameter),
            };
        }
        let index = self
            .0
            .macro_index(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        let cell = &self.0.macros[index];
        // A mapped macro reads the hosted parameter's text as its plugin does ("440 Hz",
        // "Saw"), else as a number in its units ("440"); an unmapped one a percentage.
        if let Some(normalized) =
            hosted_value(&self.0, index, text).and_then(|plain| cell.normalized_at(plain))
        {
            return Ok(normalized);
        }
        let number = leading_number(text).ok_or(PluginError::InvalidParameter)?;
        match cell.normalized_at(number) {
            Some(normalized) => Ok(normalized),
            None => Ok((number / 100.0).clamp(0.0, 1.0)),
        }
    }
}

/// The plain value `text` names for the hosted parameter macro `index` drives, read by its
/// plugin on the main thread; `None` unmapped, elsewhere, or when the plugin can't read it.
fn hosted_value(shared: &Shared, index: usize, text: &str) -> Option<f64> {
    let target = shared.macros[index].plain()?;
    shared
        .with_main(|main, _| {
            main.graph
                .slot(target.to.slot())
                .and_then(crate::slot::Slot::plugin)
                .and_then(|plugin| plugin.text_to_param(target.param_id, text))
        })
        .flatten()
        .filter(|plain| plain.is_finite())
}

/// A macro's value as the host shows it: the hosted parameter's own text for it ("440 Hz",
/// "Saw") when mapped, asked of the plugin on the main thread; elsewhere the plain value,
/// since the plugin may only be asked there. An unmapped macro shows a percentage.
fn macro_text(shared: &Shared, index: usize, normalized: f64) -> String {
    let Some(plain) = shared.macros[index].plain_at(normalized) else {
        return format!("{:.1} %", normalized * 100.0);
    };
    shared
        .with_main(|main, _| {
            main.graph
                .slot(plain.to.slot())
                .and_then(crate::slot::Slot::plugin)
                .and_then(|plugin| plugin.param_to_text(plain.param_id, plain.value))
        })
        .flatten()
        .unwrap_or_else(|| plain_text(plain.value))
}

/// A plain value with as many decimals as its size wants.
fn plain_text(plain: f64) -> String {
    match plain.abs() {
        magnitude if magnitude >= 100.0 || plain.fract() == 0.0 => format!("{plain:.0}"),
        magnitude if magnitude >= 10.0 => format!("{plain:.1}"),
        _ => format!("{plain:.2}"),
    }
}

/// The number a typed value starts with (`"440 Hz"` → 440).
fn leading_number(text: &str) -> Option<f64> {
    let text = text.trim();
    let end = text
        .char_indices()
        .find(|&(at, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && at == 0)))
        .map_or(text.len(), |(at, _)| at);
    text[..end].parse().ok()
}

/// A rack parameter change from the host, on any thread. Returns the macro's index when
/// it was a macro. A value that isn't a number changes nothing. Real-time safe: the main
/// thread takes the bypass up at its next callback (see `Idler`).
pub(crate) fn host_param(shared: &Shared, id: u32, value: f64) -> Option<usize> {
    if !value.is_finite() {
        return None;
    }
    if id == shared.spec.bypass_id {
        shared.bypass.store(value >= 0.5, Ordering::Release);
        return None;
    }
    let index = shared.macro_index(id)?;
    shared.macros[index].value.set(value.clamp(0.0, 1.0));
    Some(index)
}

/// Whether the point `(x, y)` is inside `[x, y, width, height]`.
fn contains([left, top, width, height]: [f64; 4], x: i32, y: i32) -> bool {
    let (x, y) = (f64::from(x), f64::from(y));
    x >= left && x < left + width && y >= top && y < top + height
}

#[cfg(test)]
mod tests {
    use super::{contains, leading_number, plain_text};

    #[test]
    fn typed_values_are_read_up_to_their_unit() {
        assert_eq!(leading_number("440 Hz"), Some(440.0));
        assert_eq!(leading_number(" -6.5dB"), Some(-6.5));
        assert_eq!(leading_number("50 %"), Some(50.0));
        assert_eq!(leading_number("Saw"), None);
        assert_eq!(plain_text(15_005.3), "15005");
        assert_eq!(plain_text(3.0), "3");
        assert_eq!(plain_text(0.256), "0.26");
    }

    #[test]
    fn a_control_box_holds_its_inside_and_not_its_far_edges() {
        let bypass = [300.0, 6.0, 24.0, 24.0];
        assert!(contains(bypass, 300, 6));
        assert!(contains(bypass, 312, 20));
        assert!(!contains(bypass, 324, 10), "the right edge is outside");
        assert!(!contains(bypass, 310, 30), "the bottom edge is outside");
        assert!(!contains(bypass, 299, 10));
    }
}
