//! The draft mini-curve display: the plugin's response curves drawn by the host.

use std::ffi::{CStr, c_char};
use std::ptr;

use super::handle;
use crate::abi::test_support::{
    Behaviour, GAIN_RESPONSE_AXES, RecordingHost, create_initialized, extension, plugin,
};
use crate::clap_draft::{
    CLAP_EXT_MINI_CURVE_DISPLAY, CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE,
    CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_UNSPECIFIED, ClapMiniCurveDisplayCurveData,
    ClapPluginMiniCurveDisplay,
};

/// The host's point for `y` on an axis from `min` to `max`.
fn point(y: f64, min: f64, max: f64) -> u16 {
    (1.0 + (y - min) / (max - min) * f64::from(u16::MAX - 2)).round() as u16
}

#[test]
fn the_curves_the_plugin_draws_are_rendered_on_the_hosts_axes() {
    let host = RecordingHost::default();
    let clap_host = host.clap_host();
    let (registration, _log) = plugin(Behaviour {
        metered: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &clap_host);
    let display = extension::<ClapPluginMiniCurveDisplay>(&instance, CLAP_EXT_MINI_CURVE_DISPLAY)
        .expect("offered to a plugin with curves");
    let plugin = handle(&instance);

    // SAFETY: the instance's own plugin.
    let count = unsafe { display.get_curve_count.expect("count")(plugin) };
    assert_eq!(
        count, 2,
        "the EQ and gain-reduction curves; no transfer curve"
    );

    // SAFETY: as above.
    unsafe { display.set_observed.expect("set_observed")(plugin, true) };
    assert_eq!(RecordingHost::count(&host.curves_set_dynamic), 1);

    let mut values = [[0_u16; 3]; 3];
    let mut curves: Vec<ClapMiniCurveDisplayCurveData> = values
        .iter_mut()
        .map(|values| ClapMiniCurveDisplayCurveData {
            curve_kind: -1,
            values: values.as_mut_ptr(),
            values_count: 3,
        })
        .collect();
    // SAFETY: as above, with three curves of three points each.
    let rendered = unsafe { display.render.expect("render")(plugin, curves.as_mut_ptr(), 3) };
    assert_eq!(rendered, 2);
    assert_eq!(
        curves[0].curve_kind,
        CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE as i32
    );
    assert_eq!(
        curves[1].curve_kind,
        CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_UNSPECIFIED as i32
    );
    assert_eq!(curves[2].curve_kind, -1, "no third curve");
    drop(curves);

    // The EQ curve (`x / 1000` dB) at 100, 1000 and 10000 Hz, on the host's axes.
    let axes = GAIN_RESPONSE_AXES;
    let eq: Vec<u16> = [0.1, 1.0, 10.0]
        .iter()
        .map(|&y| point(y, axes.y_min, axes.y_max))
        .collect();
    assert_eq!(values[0].to_vec(), eq);
    // The gain-reduction curve (`x / 2` dB) at -60, -30 and 0 dB, on its own axes.
    let reduction: Vec<u16> = [-30.0, -15.0, 0.0]
        .iter()
        .map(|&y| point(y, -60.0, 0.0))
        .collect();
    assert_eq!(values[1].to_vec(), reduction);
    assert_eq!(values[2], [0; 3]);
}

#[test]
fn axis_names_are_given_only_when_they_fit() {
    let (registration, _log) = plugin(Behaviour {
        metered: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let axis_name = extension::<ClapPluginMiniCurveDisplay>(&instance, CLAP_EXT_MINI_CURVE_DISPLAY)
        .and_then(|display| display.get_axis_name)
        .expect("get_axis_name");
    let mut x = [0 as c_char; 32];
    let mut y = [0 as c_char; 32];
    let name = |buffer: &[c_char]| {
        // SAFETY: the adapter NUL-terminates what it writes.
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };

    // SAFETY: the instance's own plugin and two 32-byte buffers.
    assert!(unsafe { axis_name(handle(&instance), 0, x.as_mut_ptr(), y.as_mut_ptr(), 32) });
    assert_eq!((name(&x), name(&y)), ("Frequency".into(), "Gain".into()));
    // SAFETY: as above.
    assert!(unsafe { axis_name(handle(&instance), 1, x.as_mut_ptr(), y.as_mut_ptr(), 32) });
    assert_eq!(
        (name(&x), name(&y)),
        ("Input".into(), "Gain reduction".into())
    );
    // SAFETY: as above, with less room than "Frequency" needs.
    assert!(!unsafe { axis_name(handle(&instance), 0, x.as_mut_ptr(), y.as_mut_ptr(), 5) });
    // SAFETY: as above.
    assert!(!unsafe { axis_name(handle(&instance), 2, x.as_mut_ptr(), y.as_mut_ptr(), 32) });
}

#[test]
fn a_plugin_without_curves_offers_no_curve_display() {
    let (registration, _log) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    assert!(
        extension::<ClapPluginMiniCurveDisplay>(&instance, CLAP_EXT_MINI_CURVE_DISPLAY).is_none()
    );
}
