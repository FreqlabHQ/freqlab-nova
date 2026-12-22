//! The plug-in's response curves, for the displays hosts draw in their plug-in windows
//! and on control surfaces.

use super::*;

/// The response-curve kinds `PluginParamsQuery::response_curve` takes.
mod curve_kind {
    use crate::sys::*;

    pub(super) const EQ: u32 = 0;
    pub(super) const DYNAMICS: u32 = 1;
    pub(super) const GAIN_REDUCTION: u32 = 2;

    /// The kind of an AAX curve type, if Nova has one for it.
    pub(super) fn of(curve: AAX_CTypeID) -> Option<u32> {
        match curve {
            AAX_eCurveType_EQ => Some(EQ),
            AAX_eCurveType_Dynamics => Some(DYNAMICS),
            AAX_eCurveType_Reduction => Some(GAIN_REDUCTION),
            _ => None,
        }
    }
}

pub(super) unsafe extern "system" fn get_curve_data(
    this: *mut c_void,
    curve: AAX_CTypeID,
    values: *const f32,
    count: u32,
    out: *mut f32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): `values` holds `count` inputs and `out`
    // has room for `count` outputs.
    unsafe {
        with_instance("aax GetCurveData", this, |instance| {
            let Some(kind) = curve_kind::of(curve) else {
                return AAX_ERROR_UNIMPLEMENTED;
            };
            if values.is_null() || out.is_null() {
                return AAX_ERROR_NULL_ARGUMENT;
            }
            let count = count as usize;
            // Nothing in the interface keeps a host from passing one buffer for both, or
            // two that overlap, and a shared and an exclusive slice must not: the
            // inputs are copied first.
            let x = std::slice::from_raw_parts(values, count).to_vec();
            let y = std::slice::from_raw_parts_mut(out, count);
            if instance.caps.params.response_curve(kind, &x, y) {
                AAX_SUCCESS
            } else {
                AAX_ERROR_UNIMPLEMENTED
            }
        })
    }
}

pub(super) unsafe extern "system" fn get_curve_data_meter_ids(
    _this: *mut c_void,
    _curve: AAX_CTypeID,
    _x: *mut u32,
    _y: *mut u32,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

/// The plug-in's curves carry no ranges of their own, so each kind it answers gets the
/// usual axes.
pub(super) unsafe extern "system" fn get_curve_data_display_range(
    this: *mut c_void,
    curve: AAX_CTypeID,
    x_min: *mut f32,
    x_max: *mut f32,
    y_min: *mut f32,
    y_max: *mut f32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): each out pointer is null or writable.
    unsafe {
        with_instance("aax GetCurveDataDisplayRange", this, |instance| {
            let Some(kind) = curve_kind::of(curve) else {
                return AAX_ERROR_UNIMPLEMENTED;
            };
            let eq = kind == curve_kind::EQ;
            // One value in the range says whether the plug-in has the curve at all.
            let probe = if eq { 1000.0 } else { -20.0 };
            if !instance
                .caps
                .params
                .response_curve(kind, &[probe], &mut [0.0])
            {
                return AAX_ERROR_UNIMPLEMENTED;
            }
            let (x, y) = if eq {
                ((20.0, 20_000.0), (-24.0, 24.0))
            } else {
                ((-60.0, 0.0), (-60.0, 0.0))
            };
            for (out, value) in [(x_min, x.0), (x_max, x.1), (y_min, y.0), (y_max, y.1)] {
                if !out.is_null() {
                    out.write(value);
                }
            }
            AAX_SUCCESS
        })
    }
}
