//! The binary's entry point and the descriptor table behind it, and the `LV2_Descriptor`
//! functions every plugin shares.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, OnceLock};

use nova_format_runtime::EntryRuntime;
use nova_lv2_sys::ffi::{Descriptor, Feature, Handle, MIDNAM_INTERFACE, STATE_INTERFACE};
use nova_plugin_api::layout::IoConfig;
use nova_plugin_api::{PluginDescriptor, PluginFactory};

use crate::guard;
use crate::instance::Instance;
use crate::ui::UiSlot;

/// A plugin binary's LV2 side, wrapping its core entry. `export_lv2_entry!` makes the one
/// static each binary has.
pub struct Lv2Entry {
    runtime: EntryRuntime,
    /// Built once and never changed, so each descriptor stays where the host was told.
    slots: OnceLock<Vec<Slot>>,
    /// The plugins' UIs, likewise.
    ui_slots: OnceLock<Vec<UiSlot>>,
}

impl std::fmt::Debug for Lv2Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lv2Entry")
            .field("runtime", &self.runtime)
            .field("plugins", &self.slots.get().map(Vec::len))
            .finish()
    }
}

/// One plugin's descriptor (a layout variant's, or the plugin's own), with what its
/// functions need to find the plugin again: the host hands the descriptor back to
/// `instantiate`, and the descriptor comes first.
#[repr(C)]
pub(crate) struct Slot {
    descriptor: Descriptor,
    pub(crate) entry: &'static Lv2Entry,
    pub(crate) plugin_index: usize,
    /// The main-bus configuration a variant's instances are made with; `None` for the
    /// plugin's own URI, whose instances keep the plugin's default.
    pub(crate) config: Option<IoConfig>,
    /// Owns the text `descriptor.uri` points at.
    uri: CString,
}

// SAFETY: the descriptor's pointers are to the slot's own URI and to functions, all
// immutable and living as long as the slot (the binary's lifetime).
unsafe impl Send for Slot {}
// SAFETY: as above.
unsafe impl Sync for Slot {}

impl Lv2Entry {
    /// The LV2 side of `entry`; nothing is built until the host asks.
    pub const fn new(entry: &'static dyn nova_plugin_api::PluginEntry) -> Self {
        Self {
            runtime: EntryRuntime::new(entry, "lv2"),
            slots: OnceLock::new(),
            ui_slots: OnceLock::new(),
        }
    }

    fn slots(&'static self) -> &'static [Slot] {
        self.slots.get_or_init(|| {
            let Some(factory) = self.plugin_factory() else {
                return Vec::new();
            };
            let mut slots = Vec::new();
            for index in 0..factory.plugin_count() {
                let Some(descriptor) = factory.plugin_descriptor(index) else {
                    continue;
                };
                let base = uri_of(&descriptor);
                let lv2 = descriptor.lv2;
                let midnam = lv2.is_some_and(|lv2| lv2.midnam);
                let variants = lv2.map_or(&[][..], |lv2| lv2.variants);
                // The plugin's own URI first, then each variant's.
                let uris = std::iter::once((base.clone(), None)).chain(
                    variants
                        .iter()
                        .filter(|variant| !variant.suffix.is_empty())
                        .map(|variant| (format!("{base}#{}", variant.suffix), variant.config)),
                );
                for (uri, config) in uris {
                    let Ok(uri) = CString::new(uri) else {
                        continue;
                    };
                    slots.push(Slot {
                        descriptor: Descriptor {
                            uri: uri.as_ptr(),
                            instantiate: Some(instantiate),
                            connect_port: Some(connect_port),
                            activate: Some(activate),
                            run: Some(run),
                            deactivate: Some(deactivate),
                            cleanup: Some(cleanup),
                            extension_data: Some(if midnam {
                                extension_data_with_midnam
                            } else {
                                extension_data
                            }),
                        },
                        entry: self,
                        plugin_index: index as usize,
                        config,
                        uri,
                    });
                }
            }
            slots
        })
    }

    /// One UI per plugin, in plugin order, named after the plugin's own URI: its layout
    /// variants share it. Every plugin's editor is offered, and a host asks for the one its
    /// Turtle names.
    pub(crate) fn ui_slots(&'static self) -> &'static [UiSlot] {
        self.ui_slots.get_or_init(|| {
            if !self.ensure_initialized() {
                return Vec::new();
            }
            self.slots()
                .iter()
                .filter(|slot| slot.config.is_none())
                .filter_map(|slot| UiSlot::new(self, &slot.uri.to_string_lossy()))
                .collect()
        })
    }

    pub(crate) fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        self.runtime.entry().plugin_factory()
    }

    pub(crate) fn descriptor_of(&self, index: usize) -> Option<PluginDescriptor> {
        self.plugin_factory()?
            .plugin_descriptor(u32::try_from(index).ok()?)
    }

    /// Initialises the plugin entry unless it is: at the first scan, and again for an
    /// instance made after the last one went.
    pub(crate) fn ensure_initialized(&self) -> bool {
        self.runtime.ensure_initialized(None)
    }

    pub(crate) fn retain_instance(&self) {
        self.runtime.retain_instance();
    }

    /// Counts an instance gone. LV2 has no module exit, so the entry is deinitialised
    /// when the last instance goes and initialised again by the next scan or instance.
    pub(crate) fn release_instance(&self) {
        self.runtime.deinitialize();
        self.runtime.release_instance();
    }
}

/// A plugin's URI: its own, else the one derived from its ID, as the build's is.
fn uri_of(descriptor: &PluginDescriptor) -> String {
    descriptor.lv2.map_or_else(
        || nova_lv2_sys::names::derived_uri(descriptor.id),
        |lv2| lv2.uri.to_string(),
    )
}

/// `lv2_descriptor`: plugin `index`'s descriptor, null past the last.
pub fn descriptor(entry: &'static Lv2Entry, index: u32) -> *const Descriptor {
    guard("lv2 lv2_descriptor", std::ptr::null(), || {
        if !entry.ensure_initialized() {
            return std::ptr::null();
        }
        entry
            .slots()
            .get(index as usize)
            .map_or(std::ptr::null(), |slot| {
                &slot.descriptor as *const Descriptor
            })
    })
}

/// The instance behind a handle, for a call that borrows it.
///
/// # Safety
///
/// `handle` must be null or a handle `instantiate` returned that `cleanup` hasn't freed.
unsafe fn instance<'a>(handle: Handle) -> Option<&'a Instance> {
    // SAFETY: the caller's contract: a live `Arc<Instance>` turned into a raw pointer.
    unsafe { handle.cast::<Instance>().cast_const().as_ref() }
}

unsafe extern "C" fn instantiate(
    descriptor: *const Descriptor,
    sample_rate: f64,
    bundle_path: *const c_char,
    features: *const *const Feature,
) -> Handle {
    guard("lv2 instantiate", std::ptr::null_mut(), || {
        if descriptor.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: the host hands back a descriptor `lv2_descriptor` gave it, which is the
        // first field of its `#[repr(C)]` slot.
        let slot = unsafe { &*descriptor.cast::<Slot>() };
        let bundle = (!bundle_path.is_null()).then(|| {
            // SAFETY: the host's NUL-terminated path, valid for the call.
            let path = unsafe { CStr::from_ptr(bundle_path) };
            path.to_string_lossy().into_owned()
        });
        // SAFETY: the host's null-terminated feature list, valid for the call.
        let features = unsafe { crate::instance::Features::read(features) };
        match Instance::create(
            slot.entry,
            slot.plugin_index,
            slot.config,
            sample_rate,
            &features,
        ) {
            Some(instance) => {
                log::debug!(
                    "lv2: instantiated {} from {}",
                    slot.uri.to_string_lossy(),
                    bundle.as_deref().unwrap_or("?")
                );
                Arc::into_raw(instance).cast_mut().cast()
            }
            None => std::ptr::null_mut(),
        }
    })
}

unsafe extern "C" fn connect_port(handle: Handle, port: u32, data: *mut c_void) {
    guard("lv2 connect_port", (), || {
        // SAFETY: the host's live handle.
        if let Some(instance) = unsafe { instance(handle) } {
            instance.ports.connect(port, data);
        }
    })
}

unsafe extern "C" fn activate(handle: Handle) {
    guard("lv2 activate", (), || {
        // SAFETY: the host's live handle.
        if let Some(instance) = unsafe { instance(handle) } {
            instance.activate();
        }
    })
}

unsafe extern "C" fn run(handle: Handle, frames: u32) {
    guard("lv2 run", (), || {
        // SAFETY: the host's live handle.
        if let Some(instance) = unsafe { instance(handle) } {
            // SAFETY: the host connected each port to a buffer valid for this call, or
            // left it null (`connect_port`'s contract).
            unsafe { instance.run(frames) };
        }
    })
}

unsafe extern "C" fn deactivate(handle: Handle) {
    guard("lv2 deactivate", (), || {
        // SAFETY: the host's live handle.
        if let Some(instance) = unsafe { instance(handle) } {
            instance.deactivate();
        }
    })
}

unsafe extern "C" fn cleanup(handle: Handle) {
    guard("lv2 cleanup", (), || {
        if handle.is_null() {
            return;
        }
        // SAFETY: the host's handle, which `instantiate` made from an `Arc` and which the
        // host gives up here.
        let instance = unsafe { Arc::from_raw(handle.cast::<Instance>().cast_const()) };
        instance.destroy();
    })
}

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    guard("lv2 extension_data", std::ptr::null(), || {
        // SAFETY: the host's NUL-terminated URI, valid for the call, or null.
        let Some(uri) = (unsafe { uri_bytes(uri) }) else {
            return std::ptr::null();
        };
        if uri == STATE_INTERFACE {
            (&crate::state::INTERFACE as *const nova_lv2_sys::ffi::StateInterface).cast()
        } else {
            std::ptr::null()
        }
    })
}

/// `extension_data` of a plugin that names its keys: the MIDNAM interface as well. Hosts
/// that read it take the plugin's key names over their own, so a plugin without names
/// doesn't offer it.
unsafe extern "C" fn extension_data_with_midnam(uri: *const c_char) -> *const c_void {
    guard("lv2 extension_data", std::ptr::null(), || {
        // SAFETY: the host's NUL-terminated URI, valid for the call, or null.
        match unsafe { uri_bytes(uri) } {
            Some(bytes) if bytes == MIDNAM_INTERFACE => {
                (&crate::midnam::INTERFACE as *const nova_lv2_sys::ffi::MidnamInterface).cast()
            }
            // SAFETY: the host's URI, as above.
            _ => unsafe { extension_data(uri) },
        }
    })
}

/// A URI's bytes with the NUL.
///
/// # Safety
///
/// `uri` must be null or NUL-terminated, valid for `'a`.
unsafe fn uri_bytes<'a>(uri: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: the caller's contract.
    (!uri.is_null()).then(|| unsafe { CStr::from_ptr(uri) }.to_bytes_with_nul())
}
