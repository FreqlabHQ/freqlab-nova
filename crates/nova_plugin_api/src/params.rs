use crate::{MeterKind, ParamInfo, ParamRole, PluginResult};

/// Parameter metadata, values and text conversion, for every format's parameter queries.
///
/// Values are in the parameter's host units ([`ParamInfo::min_value`] to
/// [`ParamInfo::max_value`]); backends whose format normalises to 0..1 (VST3, AU v3) do
/// that conversion themselves.
///
/// There is no setter: parameter changes arrive as events through `ProcessContext` and
/// `ParamFlushContext`.
pub trait PluginParamsQuery: Send + Sync + 'static {
    /// `[realtime-safe & thread-safe]`
    fn count(&self) -> u32;

    /// Parameter `index` (0-based, in the plugin's order). `[non-realtime & thread-safe]`
    fn get_info(&self, index: u32) -> Option<ParamInfo>;

    /// The parameter with ID `param_id` (AU and VST3 ask by ID). The default searches.
    /// `[non-realtime & thread-safe]`
    fn get_info_by_id(&self, param_id: u32) -> Option<ParamInfo> {
        (0..self.count())
            .filter_map(|index| self.get_info(index))
            .find(|info| info.id == param_id)
    }

    /// AU reads parameter values from the render thread. `[realtime-safe & thread-safe]`
    ///
    /// # Errors
    ///
    /// [`PluginError::InvalidParameter`](crate::PluginError::InvalidParameter) for an
    /// unknown `param_id`. A backend then has no value to give: CLAP `get_value` returns
    /// false, VST3 and AU skip the parameter.
    fn get_value(&self, param_id: u32) -> PluginResult<f64>;

    /// The text hosts show for `value` (in host units).
    /// `[non-realtime & thread-safe]`
    ///
    /// # Errors
    ///
    /// For an unknown `param_id`, or a value with no text. The backend fails the host's
    /// query and the host formats the number itself.
    fn value_to_text(&self, param_id: u32, value: f64) -> PluginResult<String>;

    /// The value (in host units) that `text`, typed by the user, stands for.
    /// `[non-realtime & thread-safe]`
    ///
    /// # Errors
    ///
    /// For an unknown `param_id`, or text that doesn't parse. The backend fails the
    /// host's query and the parameter keeps its value.
    fn text_to_value(&self, param_id: u32, text: &str) -> PluginResult<f64>;

    /// The longest of the parameter's names (its full name included) that is at most
    /// `max_chars` characters, for VST3 short titles and AAX short names. `None` when none
    /// fits: the backend shortens the name itself. `[non-realtime & thread-safe]`
    fn short_name(&self, _param_id: u32, _max_chars: usize) -> Option<String> {
        None
    }

    /// The parameter with a host-facing role, for VST3 `IParameterFunctionName`.
    /// `[non-realtime & thread-safe]`
    fn param_for_role(&self, _role: ParamRole) -> Option<u32> {
        None
    }

    /// The parameter that takes over VST3 parameter `old_id` of a plugin this
    /// one replaces (VST3 `IRemapParamID`). `[non-realtime & thread-safe]`
    fn param_for_vst3_old_id(&self, _old_id: u32) -> Option<u32> {
        None
    }

    /// Whether any parameter has old VST3 IDs; backends offer the remap only then.
    fn has_vst3_old_ids(&self) -> bool {
        false
    }

    /// Whether any parameter has a role, so VST3 hosts see `IParameterFunctionName` only
    /// when it answers.
    fn has_param_roles(&self) -> bool {
        false
    }

    /// What a host meter shows for parameter `param_id`, a read-only output (plugin.toml
    /// `meter`). `None` when it is no meter. `[non-realtime & thread-safe]`
    fn meter(&self, _param_id: u32) -> Option<MeterKind> {
        None
    }

    /// The gain the plugin applies now, in dB, from its gain-reduction meter: negative
    /// while it reduces the level, 0 when it doesn't (CLAP gain-adjustment metering).
    /// `None` when it has no such meter in dB; the answer is `Some` for the instance's
    /// whole life or never. `[realtime-safe & thread-safe]`
    fn gain_adjustment_db(&self) -> Option<f64> {
        None
    }

    /// Every parameter ID in the order hosts that store automation by a parameter's
    /// position list them (AU in Logic and GarageBand): the order each was first
    /// released, with the IDs of parameters the plugin no longer has, which such hosts
    /// keep as placeholders. Empty when the plugin records no order: the backend lists
    /// parameters by ID. `[non-realtime & thread-safe]`
    fn release_order(&self) -> Vec<u32> {
        Vec::new()
    }

    /// `value` (in host units) as the parameter's plain value, the one its unit names
    /// ("12 dB"), for formats whose parameters carry plain values (LV2 control ports). The
    /// default is `value`: host units that are already plain.
    /// `[realtime-safe & thread-safe]`
    fn plain_value(&self, _param_id: u32, value: f64) -> f64 {
        value
    }

    /// The inverse of [`plain_value`](Self::plain_value): a plain value in host units, clamped to
    /// the range. `[realtime-safe & thread-safe]`
    fn host_value(&self, _param_id: u32, plain: f64) -> f64 {
        plain
    }

    /// How a control's travel maps to the value, for hosts that draw their own controls
    /// (AU's `Display*` parameter flags).
    fn display_curve(&self, _param_id: u32) -> DisplayCurve {
        DisplayCurve::Linear
    }

    /// The plugin's response curve of `kind` (0: EQ, dB over Hz; 1:
    /// dynamics, output dB over input dB; 2: gain reduction, dB over input dB) at each
    /// of `x`, written to `y` (the same length), for the response displays hosts draw
    /// (CLAP's mini-curve display, AAX's curve data, AU v2's `FrequencyResponse` for the
    /// EQ curve). False when the plugin has no such curve, whatever its parameters.
    /// `[main-thread]`
    fn response_curve(&self, _kind: u32, _x: &[f32], _y: &mut [f32]) -> bool {
        false
    }

    /// The parameter whose control is at `(x, y)` in the open editor, relative to its
    /// top-left corner in [`HostGui::size_unit`](crate::HostGui::size_unit) units, for
    /// VST3 `IParameterFinder`. `None` when no control is there or no editor is open.
    /// `[main-thread]`
    fn param_at_point(&self, _x: i32, _y: i32) -> Option<u32> {
        None
    }
}

/// How a control's travel maps to a parameter's value: the value is the travel (0..1)
/// through this curve, scaled to the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayCurve {
    /// The value is proportional to the travel.
    #[default]
    Linear,
    /// Equal ratios per equal travel (frequency, time).
    Logarithmic,
    /// The value grows with the travel squared.
    Squared,
    /// With the travel cubed.
    Cubed,
    /// With the travel's square root.
    SquareRoot,
    /// With the travel's cube root.
    CubeRoot,
}
