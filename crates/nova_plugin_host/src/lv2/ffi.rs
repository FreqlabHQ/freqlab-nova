//! The C interface of LV2 plugins this host uses (`lv2/core/lv2.h`, `urid.h`,
//! `options.h`), declared here: the headers change rarely and the host needs little of
//! them.

use std::ffi::{c_char, c_void};

/// An instance of a plugin.
pub(crate) type Handle = *mut c_void;

/// The symbol a plugin library exports: its plugins' descriptors by index, null past the
/// last.
pub(crate) type DescriptorFunction = unsafe extern "C" fn(index: u32) -> *const Descriptor;

/// The name of [`DescriptorFunction`] in a plugin library.
pub(crate) const DESCRIPTOR_SYMBOL: &[u8] = b"lv2_descriptor\0";

/// `LV2_Descriptor`.
#[repr(C)]
pub(crate) struct Descriptor {
    pub(crate) uri: *const c_char,
    pub(crate) instantiate: Option<
        unsafe extern "C" fn(
            descriptor: *const Descriptor,
            sample_rate: f64,
            bundle_path: *const c_char,
            features: *const *const Feature,
        ) -> Handle,
    >,
    pub(crate) connect_port: Option<unsafe extern "C" fn(Handle, u32, *mut c_void)>,
    pub(crate) activate: Option<unsafe extern "C" fn(Handle)>,
    pub(crate) run: Option<unsafe extern "C" fn(Handle, u32)>,
    pub(crate) deactivate: Option<unsafe extern "C" fn(Handle)>,
    pub(crate) cleanup: Option<unsafe extern "C" fn(Handle)>,
    pub(crate) extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// `LV2_Feature`.
#[repr(C)]
pub(crate) struct Feature {
    pub(crate) uri: *const c_char,
    pub(crate) data: *mut c_void,
}

/// `LV2_URID_Map`.
#[repr(C)]
pub(crate) struct UridMap {
    pub(crate) handle: *mut c_void,
    pub(crate) map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

/// `LV2_URID_Unmap`.
#[repr(C)]
pub(crate) struct UridUnmap {
    pub(crate) handle: *mut c_void,
    pub(crate) unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

/// `LV2_Options_Option`; a list ends with an all-zero one.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptionsOption {
    /// `LV2_OPTIONS_INSTANCE` (0): about the instance as a whole.
    pub(crate) context: u32,
    pub(crate) subject: u32,
    pub(crate) key: u32,
    pub(crate) size: u32,
    pub(crate) value_type: u32,
    pub(crate) value: *const c_void,
}

/// `LV2_State_Status`: 0 is success.
pub(crate) type StateStatus = u32;

/// `LV2_State_Store_Function`.
pub(crate) type StoreFunction = unsafe extern "C" fn(
    handle: *mut c_void,
    key: u32,
    value: *const c_void,
    size: usize,
    value_type: u32,
    flags: u32,
) -> StateStatus;

/// `LV2_State_Retrieve_Function`.
pub(crate) type RetrieveFunction = unsafe extern "C" fn(
    handle: *mut c_void,
    key: u32,
    size: *mut usize,
    value_type: *mut u32,
    flags: *mut u32,
) -> *const c_void;

/// `LV2_State_Interface`, from `extension_data`.
#[repr(C)]
pub(crate) struct StateInterface {
    pub(crate) save: Option<
        unsafe extern "C" fn(
            Handle,
            StoreFunction,
            *mut c_void,
            u32,
            *const *const Feature,
        ) -> StateStatus,
    >,
    pub(crate) restore: Option<
        unsafe extern "C" fn(
            Handle,
            RetrieveFunction,
            *mut c_void,
            u32,
            *const *const Feature,
        ) -> StateStatus,
    >,
}

/// The URI `extension_data` gives the state interface for.
pub(crate) const STATE_INTERFACE: &[u8] = b"http://lv2plug.in/ns/ext/state#interface\0";
/// `LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE`: what a state saved for a project must be.
pub(crate) const STATE_POD_PORTABLE: u32 = 1 | 2;
