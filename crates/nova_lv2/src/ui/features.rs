//! What a host gives a UI when it makes one: its window, the plugin instance, ways to ask
//! for a size and to say a control is held, URIs as numbers, and the options describing
//! the editor's window.

use std::ffi::{CStr, c_char, c_void};

use nova_lv2_sys::ffi::{Feature, OptionsOption, UridMap};
use nova_lv2_sys::ui::{Resize, Touch};
use nova_lv2_sys::uris;

use crate::editor::Opening;

/// The features a UI was made with. Their data lives as long as the UI (LV2's contract).
pub(super) struct Features {
    /// `ui:parent`: the window the UI goes in.
    pub(super) parent: Option<*mut c_void>,
    /// `instance-access`: the plugin instance's handle.
    pub(super) instance: Option<*mut c_void>,
    map: Option<(
        *mut c_void,
        unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
    )>,
    /// `ui:resize`: the host's handle and function.
    pub(super) resize: Option<(
        *mut c_void,
        unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
    )>,
    /// `ui:touch`: the host's handle and function.
    pub(super) touch: Option<(*mut c_void, unsafe extern "C" fn(*mut c_void, u32, bool))>,
    options: Vec<OptionsOption>,
}

impl Features {
    /// Reads the host's feature list.
    ///
    /// # Safety
    ///
    /// `features` is null or the host's null-terminated list, each feature's data what its
    /// URI says.
    pub(super) unsafe fn read(features: *const *const Feature) -> Self {
        let mut found = Self {
            parent: None,
            instance: None,
            map: None,
            resize: None,
            touch: None,
            options: Vec::new(),
        };
        if features.is_null() {
            return found;
        }
        let mut at = features;
        // SAFETY: the caller's contract: a null-terminated array of feature pointers.
        while let Some(feature) = unsafe { (*at).as_ref() } {
            at = at.wrapping_add(1);
            if feature.uri.is_null() {
                continue;
            }
            // SAFETY: a feature's URI is a NUL-terminated string.
            let uri = unsafe { CStr::from_ptr(feature.uri) }.to_bytes();
            let data = feature.data;
            let is = |name: &str| uri == name.as_bytes();
            if is(uris::ui::PARENT) {
                found.parent = (!data.is_null()).then_some(data);
            } else if is(uris::instance_access::INSTANCE_ACCESS) {
                found.instance = (!data.is_null()).then_some(data);
            } else if data.is_null() {
                continue;
            } else if is(uris::urid::MAP) {
                // SAFETY: `urid:map`'s data is an `LV2_URID_Map`.
                let map = unsafe { &*data.cast::<UridMap>() };
                found.map = Some((map.handle, map.map));
            } else if is(uris::ui::RESIZE) {
                // SAFETY: the host's `ui:resize` is an `LV2UI_Resize`.
                let resize = unsafe { &*data.cast::<Resize>() };
                found.resize = Some((resize.handle, resize.ui_resize));
            } else if is(uris::ui::TOUCH) {
                // SAFETY: `ui:touch`'s data is an `LV2UI_Touch`.
                let touch = unsafe { &*data.cast::<Touch>() };
                found.touch = Some((touch.handle, touch.touch));
            } else if is(uris::options::OPTIONS) {
                let mut option = data.cast::<OptionsOption>().cast_const();
                // SAFETY: `opts:options`' data is an array ending with an all-zero option.
                while let Some(entry) = unsafe { option.as_ref() }
                    .filter(|entry| entry.key != 0 || !entry.value.is_null())
                {
                    found.options.push(*entry);
                    option = option.wrapping_add(1);
                }
            }
        }
        found
    }

    /// Whether the host maps URIs, which every UI needs.
    pub(super) fn maps(&self) -> bool {
        self.map.is_some()
    }

    /// `uri`'s number through the host's map, 0 without one.
    pub(super) fn map(&self, uri: &str) -> u32 {
        let Some((handle, map)) = self.map else {
            return 0;
        };
        let Ok(text) = std::ffi::CString::new(uri) else {
            return 0;
        };
        // SAFETY: the host's map function with its own handle and a NUL-terminated URI.
        unsafe { map(handle, text.as_ptr()) }
    }

    /// What the options say of the editor's window: its scale, title and the window it
    /// stays above.
    pub(super) fn opening(&self) -> Opening {
        let (float_type, double) = (self.map(uris::atom::FLOAT), self.map(uris::atom::DOUBLE));
        let (int, long) = (self.map(uris::atom::INT), self.map(uris::atom::LONG));
        let string = self.map(uris::atom::STRING);
        let mut opening = Opening::default();
        for option in &self.options {
            if option.value.is_null() {
                continue;
            }
            let (kind, size) = (option.value_type, option.size as usize);
            if option.key == self.map(uris::ui::SCALE_FACTOR) {
                opening.scale = float(option, float_type, double).filter(|scale| *scale > 0.0);
            } else if option.key == self.map(uris::ui::WINDOW_TITLE) && kind == string {
                // SAFETY: an `atom:String` option is `size` bytes ending with a NUL.
                let bytes = unsafe { std::slice::from_raw_parts(option.value.cast::<u8>(), size) };
                let text = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
                opening.title = std::str::from_utf8(text).ok().map(str::to_owned);
            } else if option.key == self.map(uris::ui::TRANSIENT_WINDOW_ID) {
                opening.transient = integer(option, int, long);
            }
        }
        opening
    }
}

/// A floating-point option's value, as `atom:Float` or `atom:Double`.
fn float(option: &OptionsOption, float: u32, double: u32) -> Option<f64> {
    // SAFETY: an option's value is `size` bytes of `value_type`; read unaligned.
    unsafe {
        match (option.value_type, option.size) {
            (kind, 4) if kind == float => {
                Some(f64::from(option.value.cast::<f32>().read_unaligned()))
            }
            (kind, 8) if kind == double => Some(option.value.cast::<f64>().read_unaligned()),
            _ => None,
        }
    }
}

/// An integer option's value, as `atom:Int` or `atom:Long`.
fn integer(option: &OptionsOption, int: u32, long: u32) -> Option<i64> {
    // SAFETY: as in `float`.
    unsafe {
        match (option.value_type, option.size) {
            (kind, 4) if kind == int => {
                Some(i64::from(option.value.cast::<i32>().read_unaligned()))
            }
            (kind, 8) if kind == long => Some(option.value.cast::<i64>().read_unaligned()),
            _ => None,
        }
    }
}
