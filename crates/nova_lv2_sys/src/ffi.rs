//! The C interface of LV2 (`lv2/core/lv2.h`, `urid.h`, `options.h`, `state.h`, and
//! Ardour's `midnam.h`), as both sides of it use it.

use std::ffi::{c_char, c_void};

/// An instance of a plugin.
pub type Handle = *mut c_void;

/// The symbol a plugin library exports: its plugins' descriptors by index, null past the
/// last.
pub type DescriptorFunction = unsafe extern "C" fn(index: u32) -> *const Descriptor;

/// The name of [`DescriptorFunction`] in a plugin library.
pub const DESCRIPTOR_SYMBOL: &[u8] = b"lv2_descriptor\0";

/// `LV2_Descriptor::instantiate`.
pub type InstantiateFunction = unsafe extern "C" fn(
    descriptor: *const Descriptor,
    sample_rate: f64,
    bundle_path: *const c_char,
    features: *const *const Feature,
) -> Handle;

/// `LV2_Descriptor`.
#[repr(C)]
#[derive(Debug)]
pub struct Descriptor {
    /// The plugin's URI, NUL-terminated.
    pub uri: *const c_char,
    /// Makes an instance.
    pub instantiate: Option<InstantiateFunction>,
    /// Points a port at a buffer (the audio thread's call).
    pub connect_port: Option<unsafe extern "C" fn(Handle, u32, *mut c_void)>,
    /// Readies the instance to run.
    pub activate: Option<unsafe extern "C" fn(Handle)>,
    /// One block of `n` frames.
    pub run: Option<unsafe extern "C" fn(Handle, u32)>,
    /// Ends running.
    pub deactivate: Option<unsafe extern "C" fn(Handle)>,
    /// Frees the instance.
    pub cleanup: Option<unsafe extern "C" fn(Handle)>,
    /// An extension's interface by URI, or null.
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// `LV2_Feature`; a list ends with a null pointer.
#[repr(C)]
#[derive(Debug)]
pub struct Feature {
    /// The feature's URI.
    pub uri: *const c_char,
    /// Whatever the feature's specification says.
    pub data: *mut c_void,
}

/// `LV2_URID_Map`.
#[repr(C)]
#[derive(Debug)]
pub struct UridMap {
    /// Passed back to `map`.
    pub handle: *mut c_void,
    /// A URI's number; 0 for none.
    pub map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

/// `LV2_URID_Unmap`.
#[repr(C)]
#[derive(Debug)]
pub struct UridUnmap {
    /// Passed back to `unmap`.
    pub handle: *mut c_void,
    /// A number's URI, or null.
    pub unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

/// `LV2_Options_Option`; a list ends with an all-zero one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct OptionsOption {
    /// `LV2_OPTIONS_INSTANCE` (0): about the instance as a whole.
    pub context: u32,
    /// What the option is about, in its context.
    pub subject: u32,
    /// The option's URI, mapped.
    pub key: u32,
    /// The value's size in bytes.
    pub size: u32,
    /// The value's atom type, mapped.
    pub value_type: u32,
    /// The value.
    pub value: *const c_void,
}

/// `LV2_State_Status`: 0 is success.
pub type StateStatus = u32;
/// `LV2_STATE_SUCCESS`.
pub const STATE_SUCCESS: StateStatus = 0;
/// `LV2_STATE_ERR_UNKNOWN`.
pub const STATE_ERR_UNKNOWN: StateStatus = 1;
/// `LV2_STATE_ERR_BAD_TYPE`.
pub const STATE_ERR_BAD_TYPE: StateStatus = 2;
/// `LV2_STATE_ERR_NO_PROPERTY`.
pub const STATE_ERR_NO_PROPERTY: StateStatus = 5;

/// `LV2_State_Store_Function`.
pub type StoreFunction = unsafe extern "C" fn(
    handle: *mut c_void,
    key: u32,
    value: *const c_void,
    size: usize,
    value_type: u32,
    flags: u32,
) -> StateStatus;

/// `LV2_State_Retrieve_Function`.
pub type RetrieveFunction = unsafe extern "C" fn(
    handle: *mut c_void,
    key: u32,
    size: *mut usize,
    value_type: *mut u32,
    flags: *mut u32,
) -> *const c_void;

/// `LV2_State_Interface::save`.
pub type SaveFunction = unsafe extern "C" fn(
    Handle,
    StoreFunction,
    *mut c_void,
    u32,
    *const *const Feature,
) -> StateStatus;

/// `LV2_State_Interface::restore`.
pub type RestoreFunction = unsafe extern "C" fn(
    Handle,
    RetrieveFunction,
    *mut c_void,
    u32,
    *const *const Feature,
) -> StateStatus;

/// `LV2_State_Interface`, from `extension_data`.
#[repr(C)]
#[derive(Debug)]
pub struct StateInterface {
    /// Stores the plugin's properties through the host's function.
    pub save: Option<SaveFunction>,
    /// Asks the host's function for the plugin's properties.
    pub restore: Option<RestoreFunction>,
}

/// The URI `extension_data` gives the state interface for.
pub const STATE_INTERFACE: &[u8] = b"http://lv2plug.in/ns/ext/state#interface\0";
/// `LV2_STATE_IS_POD`: plain data, no pointers.
pub const STATE_IS_POD: u32 = 1;
/// `LV2_STATE_IS_PORTABLE`: nothing tied to this machine.
pub const STATE_IS_PORTABLE: u32 = 2;
/// `LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE`: what a state saved for a project must be.
pub const STATE_POD_PORTABLE: u32 = STATE_IS_POD | STATE_IS_PORTABLE;

/// Ardour's `LV2_Midnam_Interface`, from `extension_data`: the plugin's MIDNAM document
/// and the model name it gives, each a string the host hands back to `free`.
#[repr(C)]
#[derive(Debug)]
pub struct MidnamInterface {
    /// The MIDNAM XML, or null for none.
    pub midnam: Option<unsafe extern "C" fn(Handle) -> *mut c_char>,
    /// The document's model name, unique to the instance, or null.
    pub model: Option<unsafe extern "C" fn(Handle) -> *mut c_char>,
    /// Frees a string `midnam` or `model` returned (null is ignored).
    pub free: Option<unsafe extern "C" fn(*mut c_char)>,
}

/// The URI `extension_data` gives the MIDNAM interface for.
pub const MIDNAM_INTERFACE: &[u8] = b"http://ardour.org/lv2/midnam#interface\0";

/// Ardour's `LV2_Midnam`, the `midnam#update` feature's data: `update` has the host read
/// the document again. Callable from `run`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MidnamUpdate {
    /// Passed back to `update`.
    pub handle: *mut c_void,
    /// Tells the host the document changed.
    pub update: Option<unsafe extern "C" fn(*mut c_void)>,
}
