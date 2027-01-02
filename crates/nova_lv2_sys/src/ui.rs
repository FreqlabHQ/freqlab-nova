//! The C interface of LV2 user interfaces (`lv2/ui/ui.h`, and `options.h`'s interface), as
//! a host loading a UI and a plugin exporting one both use it.

use std::ffi::{c_char, c_void};

use crate::ffi::{Feature, OptionsOption};

/// A UI instance.
pub type UiHandle = *mut c_void;

/// The host's side of a UI: passed back to its callbacks.
pub type Controller = *mut c_void;

/// `LV2UI_Write_Function`: the UI writes to one of the plugin's ports. `protocol` 0 is a
/// control port's `float`; otherwise the mapped protocol (`atom:eventTransfer`).
pub type WriteFunction = unsafe extern "C" fn(
    controller: Controller,
    port_index: u32,
    buffer_size: u32,
    protocol: u32,
    buffer: *const c_void,
);

/// The symbol a UI library exports: its UIs' descriptors by index, null past the last.
pub type DescriptorFunction = unsafe extern "C" fn(index: u32) -> *const UiDescriptor;

/// The name of [`DescriptorFunction`] in a UI library.
pub const DESCRIPTOR_SYMBOL: &[u8] = b"lv2ui_descriptor\0";

/// `LV2UI_Descriptor::instantiate`.
pub type InstantiateFunction = unsafe extern "C" fn(
    descriptor: *const UiDescriptor,
    plugin_uri: *const c_char,
    bundle_path: *const c_char,
    write_function: WriteFunction,
    controller: Controller,
    widget: *mut *mut c_void,
    features: *const *const Feature,
) -> UiHandle;

/// `LV2UI_Descriptor`.
#[repr(C)]
#[derive(Debug)]
pub struct UiDescriptor {
    /// The UI's URI, NUL-terminated.
    pub uri: *const c_char,
    /// Makes a UI; `widget` is set to its window (or the toolkit's widget).
    pub instantiate: Option<InstantiateFunction>,
    /// Ends a UI.
    pub cleanup: Option<unsafe extern "C" fn(UiHandle)>,
    /// A port's new value (`protocol` 0: a `float`) or an atom the plugin sent.
    pub port_event: Option<unsafe extern "C" fn(UiHandle, u32, u32, u32, *const c_void)>,
    /// An extension's interface by URI, or null.
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// `LV2UI_Resize`: the host's feature (the UI asks for a size) and the UI's extension data
/// (the host gives it one). Non-zero is a refusal.
#[repr(C)]
#[derive(Debug)]
pub struct Resize {
    /// The host's controller, or the UI's handle.
    pub handle: *mut c_void,
    /// Asks for, or gives, a size in the window system's units.
    pub ui_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

/// `LV2UI_Idle_Interface`: the host calls `idle` on its UI thread; non-zero means the UI
/// closed.
#[repr(C)]
#[derive(Debug)]
pub struct IdleInterface {
    /// Runs the UI's pending work.
    pub idle: unsafe extern "C" fn(UiHandle) -> i32,
}

/// `LV2UI_Touch`: the UI says the user took hold of, or let go of, a control.
#[repr(C)]
#[derive(Debug)]
pub struct Touch {
    /// The host's controller.
    pub handle: *mut c_void,
    /// `grabbed`: true at the start of the gesture, false at its end.
    pub touch: unsafe extern "C" fn(*mut c_void, u32, bool),
}

/// `LV2UI_Port_Map`.
#[repr(C)]
#[derive(Debug)]
pub struct PortMap {
    /// The host's controller.
    pub handle: *mut c_void,
    /// A port's index by symbol, or [`INVALID_PORT_INDEX`].
    pub port_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

/// `LV2UI_INVALID_PORT_INDEX`.
pub const INVALID_PORT_INDEX: u32 = u32::MAX;

/// `LV2_Options_Status`: 0 is success.
pub type OptionsStatus = u32;
/// `LV2_OPTIONS_SUCCESS`.
pub const OPTIONS_SUCCESS: OptionsStatus = 0;
/// `LV2_OPTIONS_ERR_UNKNOWN`.
pub const OPTIONS_ERR_UNKNOWN: OptionsStatus = 1;
/// `LV2_OPTIONS_ERR_BAD_KEY`.
pub const OPTIONS_ERR_BAD_KEY: OptionsStatus = 4;
/// `LV2_OPTIONS_ERR_BAD_VALUE`.
pub const OPTIONS_ERR_BAD_VALUE: OptionsStatus = 8;

/// `LV2_Options_Interface`, a plugin's or UI's extension data: the host reads or sets
/// options after instantiation. Each list ends with an all-zero option.
#[repr(C)]
#[derive(Debug)]
pub struct OptionsInterface {
    /// Fills in the values of the options asked for.
    pub get: unsafe extern "C" fn(*mut c_void, *mut OptionsOption) -> OptionsStatus,
    /// Takes new values.
    pub set: unsafe extern "C" fn(*mut c_void, *const OptionsOption) -> OptionsStatus,
}

/// The URI `extension_data` gives [`IdleInterface`] for.
pub const IDLE_INTERFACE: &[u8] = b"http://lv2plug.in/ns/extensions/ui#idleInterface\0";
/// The URI `extension_data` gives a UI's own [`Resize`] for.
pub const RESIZE_INTERFACE: &[u8] = b"http://lv2plug.in/ns/extensions/ui#resize\0";
/// The URI `extension_data` gives [`OptionsInterface`] for.
pub const OPTIONS_INTERFACE: &[u8] = b"http://lv2plug.in/ns/ext/options#interface\0";
