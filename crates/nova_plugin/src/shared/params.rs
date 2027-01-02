//! The parameter queries, and host parameter changes applied to the store.

use std::sync::Arc;

use nova_params::{MeterKind, ParamKind};
use nova_plugin_api::{
    ParamFlags, ParamInfo, ParamRole, PluginError, PluginParamsQuery, PluginResult,
};

use super::Shared;

pub(crate) struct ParamsExtension(pub(crate) Arc<Shared>);

/// Stores `new` in `current` and says whether it differed.
fn replace_if_changed<T: PartialEq>(current: &parking_lot::Mutex<T>, new: T) -> bool {
    let mut current = current.lock();
    if *current == new {
        return false;
    }
    *current = new;
    true
}

impl Shared {
    /// `[main-thread]` Every parameter's name from `Dsp::param_name`, by index.
    pub(crate) fn computed_param_names(&self) -> Vec<Option<String>> {
        self.with_param_state(|state| {
            (0..self.info.params.len())
                .map(|index| (self.constants.name)(index, state))
                .collect()
        })
    }

    /// `[main-thread]` The note names hosts show: `Dsp::note_names`' (with
    /// `NOTE_NAMES_FOLLOW_STATE`), else plugin.toml's. Keys past 127 and channels past 15
    /// are left out.
    pub(crate) fn computed_note_names(&self) -> Vec<nova_plugin_api::CurrentNoteName> {
        let from_state = self
            .constants
            .note_names
            .and_then(|names| self.with_param_state(names));
        let Some(names) = from_state else {
            return self.info.note_names.iter().map(Into::into).collect();
        };
        names
            .into_iter()
            .filter(|name| name.key <= 127 && name.channel.is_none_or(|channel| channel <= 15))
            .map(|name| nova_plugin_api::CurrentNoteName {
                name: name.name,
                port: -1,
                key: i16::from(name.key),
                channel: name.channel.map_or(-1, i16::from),
            })
            .collect()
    }

    /// `[main-thread]` The controller pages hosts show: `Dsp::remote_pages`' (with
    /// `REMOTE_PAGES_FOLLOW_STATE`), else plugin.toml's. An index that isn't a
    /// parameter's leaves its slot empty.
    pub(crate) fn computed_remote_pages(&self) -> Vec<nova_plugin_api::CurrentRemoteControlsPage> {
        use nova_plugin_api::RemoteControlsPage;
        let from_state = self
            .constants
            .remote_pages
            .and_then(|pages| self.with_param_state(pages));
        let Some(pages) = from_state else {
            return self.info.remote_pages.iter().map(Into::into).collect();
        };
        pages
            .into_iter()
            .map(|page| {
                let mut params = [RemoteControlsPage::EMPTY_SLOT; 8];
                for (slot, index) in params.iter_mut().zip(&page.params) {
                    if let Some(spec) = index.and_then(|index| self.info.params.get(index)) {
                        *slot = spec.id;
                    }
                }
                nova_plugin_api::CurrentRemoteControlsPage {
                    section: page.section,
                    id: page.id,
                    name: page.name,
                    params,
                }
            })
            .collect()
    }

    /// `[main-thread]` Asks the plugin for its parameter names, note names and controller
    /// pages again, and tells the host about each that changed: the names and the values'
    /// text to read again, the note names, the pages.
    pub(crate) fn refresh_host_info(&self) {
        self.host_info_stale
            .store(false, std::sync::atomic::Ordering::Release);
        if replace_if_changed(&self.param_names, self.computed_param_names()) {
            self.gestures.host_params.rescan(
                nova_plugin_api::ParamRescanFlags::INFO | nova_plugin_api::ParamRescanFlags::TEXT,
            );
        }
        if replace_if_changed(&self.note_names, self.computed_note_names())
            && let Some(note_ports) = &self.host.note_ports
        {
            note_ports.note_names_changed();
        }
        if replace_if_changed(&self.remote_pages, self.computed_remote_pages()) {
            self.gestures.host_params.remote_controls_changed();
        }
    }

    /// The name parameter `index` shows instead of plugin.toml's: the editor's
    /// (`nova.param.rename`), else `Dsp::param_name`'s.
    fn runtime_name(&self, index: usize) -> Option<String> {
        let renamed = self.name_overrides.lock().get(index).cloned().flatten();
        renamed.or_else(|| self.param_names.lock().get(index).cloned().flatten())
    }
}

fn param_flags(spec: &nova_params::ParamSpec) -> ParamFlags {
    ParamFlags {
        is_stepped: spec.is_stepped(),
        is_periodic: false,
        is_hidden: spec.hidden,
        is_readonly: spec.readonly,
        is_bypass: spec.bypass,
        is_automatable: spec.automatable,
        is_automatable_per_note_id: false,
        is_automatable_per_key: false,
        is_automatable_per_channel: false,
        is_automatable_per_port: false,
        // CLAP modulation: an offset the host adds on top of the value without moving it.
        // Every automatable, visible parameter except bypass; per-note modulation for
        // `polyphonic = true`.
        is_modulatable: spec.automatable && !spec.bypass && !spec.hidden,
        is_modulatable_per_note_id: spec.polyphonic,
        is_modulatable_per_key: spec.polyphonic,
        is_modulatable_per_channel: spec.polyphonic,
        is_modulatable_per_port: spec.polyphonic,
        requires_process: false,
        // Bypass is an enum so hosts can show their native bypass control.
        is_enum: matches!(spec.kind, ParamKind::Choice | ParamKind::Bool),
        is_meta: spec.meta,
        is_inverted: spec.inverted,
        hide_in_generic_ui: spec.hide_in_generic_ui,
        is_reversed: spec.reversed,
    }
}

/// The meter hosts read as the plugin's gain adjustment: the first `gain-reduction` meter
/// in dB, else the first `expander-gain-reduction` one.
fn gain_reduction_meter(params: &[nova_params::ParamSpec]) -> Option<usize> {
    let in_db = |spec: &nova_params::ParamSpec, kind| {
        spec.meter == Some(kind) && spec.unit.eq_ignore_ascii_case("dB")
    };
    [MeterKind::GainReduction, MeterKind::ExpanderGainReduction]
        .into_iter()
        .find_map(|kind| params.iter().position(|spec| in_db(spec, kind)))
}

impl PluginParamsQuery for ParamsExtension {
    fn count(&self) -> u32 {
        self.0.info.params.len() as u32
    }

    fn get_info(&self, index: u32) -> Option<ParamInfo> {
        let spec = self.0.info.params.get(index as usize)?;
        let (min, max) = spec.host_range();
        let name = self
            .0
            .runtime_name(index as usize)
            .unwrap_or_else(|| spec.name.to_string());
        Some(ParamInfo {
            id: spec.id,
            name,
            // The CLAP module is the group's path of names ("Oscillator/Filter").
            module: self
                .0
                .info
                .groups
                .iter()
                .find(|(id, _)| *id == spec.group)
                .map_or(spec.group, |(_, path)| path)
                .to_string(),
            unit: spec.unit.to_string(),
            min_value: min,
            max_value: max,
            default_value: spec.to_host(spec.default),
            flags: param_flags(spec),
        })
    }

    fn get_value(&self, param_id: u32) -> PluginResult<f64> {
        let spec = self
            .0
            .params
            .spec(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        let value = self
            .0
            .params
            .get(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        Ok(spec.to_host(value))
    }

    fn value_to_text(&self, param_id: u32, value: f64) -> PluginResult<String> {
        let spec = self
            .0
            .params
            .spec(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        let index = self
            .0
            .params
            .index_of(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        Ok(self.0.format_param(index, spec.from_host(value)))
    }

    fn text_to_value(&self, param_id: u32, text: &str) -> PluginResult<f64> {
        let spec = self
            .0
            .params
            .spec(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        let index = self
            .0
            .params
            .index_of(param_id)
            .ok_or(PluginError::InvalidParameter)?;
        let plain = self
            .0
            .parse_param(index, text)
            .ok_or(PluginError::InvalidParameter)?;
        Ok(spec.to_host(plain))
    }

    /// From the parameter's taper: a power taper's exponent picks the nearest curve AU can
    /// show.
    fn display_curve(&self, param_id: u32) -> nova_plugin_api::DisplayCurve {
        use nova_params::Taper;
        use nova_plugin_api::DisplayCurve;
        let Some(index) = self.0.params.index_of(param_id) else {
            return DisplayCurve::Linear;
        };
        let spec = &self.0.info.params[index];
        match spec.taper {
            Taper::Log if spec.min > 0.0 => DisplayCurve::Logarithmic,
            Taper::Power if spec.skew > 0.0 => {
                // value = travel ^ (1 / skew)
                let exponent = 1.0 / spec.skew;
                if exponent > 2.5 {
                    DisplayCurve::Cubed
                } else if exponent > 1.5 {
                    DisplayCurve::Squared
                } else if exponent < 0.4 {
                    DisplayCurve::CubeRoot
                } else if exponent < 2.0 / 3.0 {
                    DisplayCurve::SquareRoot
                } else {
                    DisplayCurve::Linear
                }
            }
            _ => DisplayCurve::Linear,
        }
    }

    /// plugin.toml's `short_name` or the name itself, whichever is longest and fits. A
    /// parameter renamed at run time (`nova.param.rename` or `Dsp::param_name`) offers only
    /// its new name.
    fn short_name(&self, param_id: u32, max_chars: usize) -> Option<String> {
        let index = self.0.params.index_of(param_id)?;
        let spec = &self.0.info.params[index];
        let renamed = self.0.runtime_name(index);
        let fits = |name: &str| !name.is_empty() && name.chars().count() <= max_chars;
        match renamed {
            Some(name) => fits(&name).then_some(name),
            None => [spec.name, spec.short_name]
                .into_iter()
                .filter(|name| fits(name))
                .max_by_key(|name| name.chars().count())
                .map(str::to_string),
        }
    }

    fn meter(&self, param_id: u32) -> Option<MeterKind> {
        self.0.params.spec(param_id)?.meter
    }

    /// The meter's distance from its default, which plugin.toml requires to be no
    /// reduction: a meter from 0 to 30 dB and one from -30 to 0 dB both read as a cut.
    fn gain_adjustment_db(&self) -> Option<f64> {
        let index = gain_reduction_meter(self.0.info.params)?;
        let reduction = (self.0.params.get_at(index) - self.0.info.params[index].default).abs();
        Some(if reduction.is_finite() {
            -reduction
        } else {
            0.0
        })
    }

    fn plain_value(&self, param_id: u32, value: f64) -> f64 {
        self.0
            .params
            .spec(param_id)
            .map_or(value, |spec| spec.from_host(value))
    }

    fn host_value(&self, param_id: u32, plain: f64) -> f64 {
        self.0
            .params
            .spec(param_id)
            .map_or(plain, |spec| spec.to_host(plain))
    }

    fn release_order(&self) -> Vec<u32> {
        self.0.info.param_order.to_vec()
    }

    fn response_curve(&self, kind: u32, x: &[f32], y: &mut [f32]) -> bool {
        let Some(kind) = crate::CurveKind::from_u32(kind) else {
            return false;
        };
        let curve = self.0.constants.response_curve;
        if x.len() != y.len() {
            return false;
        }
        let params: Vec<f32> = (0..self.0.info.params.len())
            .map(|index| self.0.params.get_at(index) as f32)
            .collect();
        let answered = curve(kind, &params, x, y);
        // Hosts draw what they get: nothing that isn't a number.
        answered && y.iter().all(|value| value.is_finite())
    }

    fn get_info_by_id(&self, param_id: u32) -> Option<ParamInfo> {
        self.get_info(self.0.params.index_of(param_id)? as u32)
    }

    fn param_for_role(&self, role: ParamRole) -> Option<u32> {
        self.0
            .info
            .params
            .iter()
            .find(|spec| spec.role == Some(role))
            .map(|spec| spec.id)
    }

    fn has_param_roles(&self) -> bool {
        self.0.info.params.iter().any(|spec| spec.role.is_some())
    }

    fn param_for_vst3_old_id(&self, old_id: u32) -> Option<u32> {
        self.0
            .info
            .params
            .iter()
            .find(|spec| spec.vst3_old_ids.contains(&old_id))
            .map(|spec| spec.id)
    }

    fn has_vst3_old_ids(&self) -> bool {
        self.0
            .info
            .params
            .iter()
            .any(|spec| !spec.vst3_old_ids.is_empty())
    }

    fn param_at_point(&self, x: i32, y: i32) -> Option<u32> {
        self.0.editor.controls.param_at(x, y)
    }
}

/// `[any-thread]` Applies host parameter events (from process or flush) to the store.
/// Non-finite values (a buggy modulator, a corrupt automation lane) are ignored rather
/// than jumping the parameter to an end of its range.
pub(crate) fn apply_host_param(
    shared: &Shared,
    param_id: u32,
    host_value: f64,
) -> Option<(usize, f64)> {
    if !host_value.is_finite() {
        return None;
    }
    let index = shared.params.index_of(param_id)?;
    if shared.info.params[index].readonly {
        return None; // Outputs are written by the DSP only.
    }
    let spec = &shared.info.params[index];
    Some((
        index,
        shared.params.set_at(index, spec.from_host(host_value)),
    ))
}

#[cfg(test)]
mod tests;
