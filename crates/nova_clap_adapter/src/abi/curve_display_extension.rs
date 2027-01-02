//! CLAP mini-curve-display (draft): the plugin's response curves (`Dsp::response_curve`)
//! drawn small by the host, in its mixer.

use std::ffi::c_char;

use clap_sys::plugin::clap_plugin;
use nova_plugin_api::PluginParamsQuery;

use super::ffi::{ffi_bool, ffi_u32, ffi_unit, write_c_str_buffer};
use super::{PluginInstanceState, PluginRuntime, Via};
use crate::clap_draft::{
    CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE,
    CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_TRANSFER_CURVE,
    CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_UNSPECIFIED, ClapMiniCurveDisplayCurveData,
    ClapMiniCurveDisplayCurveHints, ClapPluginMiniCurveDisplay,
};

pub(super) static MINI_CURVE_DISPLAY: ClapPluginMiniCurveDisplay = ClapPluginMiniCurveDisplay {
    get_curve_count: Some(curve_count),
    render: Some(render),
    set_observed: Some(set_observed),
    get_axis_name: Some(axis_name),
};

/// One of the core's response curves as a CLAP curve.
#[derive(Debug, PartialEq)]
pub(super) struct Curve {
    /// The `PluginParamsQuery::response_curve` kind.
    kind: u32,
    /// The CLAP curve kind.
    clap_kind: u32,
    /// The axes when the host doesn't give its own.
    axes: ClapMiniCurveDisplayCurveHints,
    /// The x values are spaced evenly in ratio (frequencies) rather than in difference.
    log_x: bool,
    /// A value on the x axis, for asking whether the plugin draws the curve.
    probe: f32,
    x_name: &'static str,
    y_name: &'static str,
}

/// Every curve the core knows, in the order the host stacks them. The gain-reduction curve
/// (reduction over input level, as AAX draws it) has no CLAP kind of its own; the axes are
/// AAX's.
const CURVES: [Curve; 3] = [
    Curve {
        kind: 0,
        clap_kind: CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE,
        axes: ClapMiniCurveDisplayCurveHints {
            x_min: 20.0,
            x_max: 20_000.0,
            y_min: -24.0,
            y_max: 24.0,
        },
        log_x: true,
        probe: 1000.0,
        x_name: "Frequency",
        y_name: "Gain",
    },
    Curve {
        kind: 1,
        clap_kind: CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_TRANSFER_CURVE,
        axes: ClapMiniCurveDisplayCurveHints {
            x_min: -60.0,
            x_max: 0.0,
            y_min: -60.0,
            y_max: 0.0,
        },
        log_x: false,
        probe: -20.0,
        x_name: "Input",
        y_name: "Output",
    },
    Curve {
        kind: 2,
        clap_kind: CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_UNSPECIFIED,
        axes: ClapMiniCurveDisplayCurveHints {
            x_min: -60.0,
            x_max: 0.0,
            y_min: -60.0,
            y_max: 0.0,
        },
        log_x: false,
        probe: -20.0,
        x_name: "Input",
        y_name: "Gain reduction",
    },
];

/// The curves the plugin draws, asked once at `plugin.init`: a plugin answers false for a
/// curve it never draws. `[main-thread]`
pub(super) fn drawn(params: &dyn PluginParamsQuery) -> Vec<&'static Curve> {
    CURVES
        .iter()
        .filter(|curve| params.response_curve(curve.kind, &[curve.probe], &mut [0.0]))
        .collect()
}

/// Offered only to a plugin that draws a curve.
pub(super) fn provided(runtime: &PluginRuntime) -> bool {
    !runtime.curves.is_empty()
}

/// `count` x values across the axis, ends included.
fn x_values(curve: &Curve, axes: &ClapMiniCurveDisplayCurveHints, count: usize) -> Vec<f32> {
    let last = count.saturating_sub(1).max(1) as f64;
    (0..count)
        .map(|index| {
            let t = index as f64 / last;
            let x = if curve.log_x {
                axes.x_min * (axes.x_max / axes.x_min).powf(t)
            } else {
                axes.x_min + t * (axes.x_max - axes.x_min)
            };
            x as f32
        })
        .collect()
}

/// A y value as the host's point: 1 at the bottom of the axis, `u16::MAX - 1` at the top,
/// clamped to them; 0 (not drawn) for a value that isn't a number.
fn point(y: f32, axes: &ClapMiniCurveDisplayCurveHints) -> u16 {
    if !y.is_finite() {
        return 0;
    }
    let top = f64::from(u16::MAX - 1);
    let t = (f64::from(y) - axes.y_min) / (axes.y_max - axes.y_min);
    (1.0 + t * (top - 1.0)).round().clamp(1.0, top) as u16
}

/// The host's axes for `curve` when they make sense for it, else the curve's own.
fn axes(instance: &PluginInstanceState, curve: &Curve) -> ClapMiniCurveDisplayCurveHints {
    let usable = |axes: &ClapMiniCurveDisplayCurveHints| {
        let finite = [axes.x_min, axes.x_max, axes.y_min, axes.y_max]
            .iter()
            .all(|value| value.is_finite());
        finite
            && axes.x_max > axes.x_min
            && axes.y_max > axes.y_min
            && (!curve.log_x || axes.x_min > 0.0)
    };
    instance
        .host_curve_display
        .hints(curve.clap_kind)
        .filter(usable)
        .unwrap_or(curve.axes)
}

/// Fills `points` with the curve at the current parameter values; false, leaving them
/// undrawn, when the plugin doesn't answer.
fn fill(
    params: &dyn PluginParamsQuery,
    curve: &Curve,
    axes: &ClapMiniCurveDisplayCurveHints,
    points: &mut [u16],
) -> bool {
    let x = x_values(curve, axes, points.len());
    let mut y = vec![0.0; points.len()];
    let drawn = params.response_curve(curve.kind, &x, &mut y);
    for (point_out, y) in points.iter_mut().zip(&y) {
        *point_out = if drawn { point(*y, axes) } else { 0 };
    }
    drawn
}

unsafe extern "C" fn curve_count(plugin: *const clap_plugin) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        unsafe { PluginInstanceState::initialized(plugin, "mini_curve.count", Via::MainThread) }
            .map_or(0, |(_, runtime)| runtime.curves.len() as u32)
    })
}

unsafe extern "C" fn render(
    plugin: *const clap_plugin,
    curves: *mut ClapMiniCurveDisplayCurveData,
    curves_size: u32,
) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "mini_curve.render", Via::MainThread)
        }) else {
            return 0;
        };
        if curves.is_null() {
            log::warn!("mini_curve.render: null curves");
            return 0;
        }
        // SAFETY: the host's `curves_size` curves, writable for the call.
        let targets = unsafe { std::slice::from_raw_parts_mut(curves, curves_size as usize) };
        let mut rendered = 0;
        for (target, curve) in targets.iter_mut().zip(&runtime.curves) {
            target.curve_kind = curve.clap_kind as i32;
            if !target.values.is_null() && target.values_count > 0 {
                // SAFETY: the host's buffer of `values_count` points for this curve.
                let points = unsafe {
                    std::slice::from_raw_parts_mut(target.values, target.values_count as usize)
                };
                let axes = axes(instance, curve);
                fill(runtime.parameters.as_ref(), curve, &axes, points);
            }
            rendered += 1;
        }
        rendered
    })
}

/// The curves follow the parameters, so once the host looks at them it is told to render
/// them again as it draws.
unsafe extern "C" fn set_observed(plugin: *const clap_plugin, is_observed: bool) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, _)) = (unsafe {
            PluginInstanceState::initialized(plugin, "mini_curve.set_observed", Via::MainThread)
        }) else {
            return;
        };
        if is_observed {
            instance.host_curve_display.set_dynamic();
        }
    });
}

unsafe extern "C" fn axis_name(
    plugin: *const clap_plugin,
    curve_index: u32,
    x_name: *mut c_char,
    y_name: *mut c_char,
    name_capacity: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "mini_curve.get_axis_name", Via::MainThread)
        }) else {
            return false;
        };
        let Some(curve) = runtime.curves.get(curve_index as usize) else {
            log::warn!("mini_curve.get_axis_name: invalid index={curve_index}");
            return false;
        };
        let fits = [curve.x_name, curve.y_name]
            .iter()
            .all(|name| name.len() < name_capacity as usize);
        // SAFETY: the host's buffers of `name_capacity` bytes each (null is refused).
        let written = unsafe {
            write_c_str_buffer(x_name, name_capacity, curve.x_name)
                && write_c_str_buffer(y_name, name_capacity, curve.y_name)
        };
        fits && written
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequencies_are_spaced_in_ratio_and_levels_in_steps() {
        let eq = &CURVES[0];
        let x = x_values(eq, &eq.axes, 4);
        let expected = [20.0, 200.0, 2000.0, 20_000.0];
        for (x, expected) in x.iter().zip(expected) {
            assert!((x / expected - 1.0).abs() < 1e-5, "{x} {expected}");
        }
        let transfer = &CURVES[1];
        assert_eq!(x_values(transfer, &transfer.axes, 3), [-60.0, -30.0, 0.0]);
        assert_eq!(x_values(transfer, &transfer.axes, 1), [-60.0]);
    }

    #[test]
    fn levels_become_points_inside_the_drawn_range() {
        let axes = CURVES[0].axes;
        assert_eq!(point(-24.0, &axes), 1);
        assert_eq!(point(24.0, &axes), u16::MAX - 1);
        assert_eq!(point(0.0, &axes), 32768, "the middle of 1..=65534");
        assert_eq!(point(-100.0, &axes), 1, "below the axis: its bottom");
        assert_eq!(point(100.0, &axes), u16::MAX - 1);
        assert_eq!(point(f32::NAN, &axes), 0, "not drawn");
    }
}
