//! The module's entry points and the process-wide state behind them: the shared entry
//! runtime (the plugin entry's one-time init, logging, the live instance count), the
//! module's reference count and the class list.

use std::ffi::c_void;
use std::sync::OnceLock;

use nova_format_runtime::EntryRuntime;
use nova_plugin_api::{PluginDescriptor, PluginFactory, PresetDescriptor};
use parking_lot::Mutex;
use vst3::ComWrapper;
use vst3::Steinberg::IPluginFactory;

use crate::controller::ControllerShape;
use crate::factory::{Classes, Factory};
use crate::guard;

/// A plugin binary's VST3 module, wrapping its core entry. `export_vst3_entry!` makes the
/// one static each binary has.
pub struct Vst3Entry {
    runtime: EntryRuntime,
    state: Mutex<ModuleState>,
    classes: OnceLock<Classes>,
}

struct ModuleState {
    /// Module entries (`bundleEntry`, `InitDll`, `ModuleEntry`) not yet matched by an exit.
    module_refs: u32,
    /// Which optional controller interfaces each plugin has, once an instance has said.
    shapes: Vec<Option<ControllerShape>>,
}

impl std::fmt::Debug for Vst3Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Vst3Entry");
        debug
            .field("runtime", &self.runtime)
            .field("classes_built", &self.classes.get().is_some());
        // A tried lock: formatting must not wait on the host's module entry points.
        if let Some(state) = self.state.try_lock() {
            debug.field("module_refs", &state.module_refs);
        }
        debug.finish_non_exhaustive()
    }
}

impl Vst3Entry {
    /// The module state for `entry`'s plugins; nothing is built until the host asks.
    pub const fn new(entry: &'static dyn nova_plugin_api::PluginEntry) -> Self {
        Self {
            runtime: EntryRuntime::new(entry, "vst3"),
            state: Mutex::new(ModuleState {
                module_refs: 0,
                shapes: Vec::new(),
            }),
            classes: OnceLock::new(),
        }
    }

    /// Initialises the plugin entry once, whichever export the host calls first: hosts call
    /// `GetPluginFactory` without the module entry on some systems.
    fn ensure_initialized(&self) -> bool {
        self.runtime.ensure_initialized(None)
    }

    fn module_entry(&self) -> bool {
        self.state.lock().module_refs += 1;
        self.ensure_initialized()
    }

    /// The last exit deinitialises the plugin entry, or leaves that to the release of the
    /// last instance when the host still holds some.
    fn module_exit(&self) -> bool {
        let last = {
            let mut state = self.state.lock();
            if state.module_refs == 0 {
                return false;
            }
            state.module_refs -= 1;
            state.module_refs == 0
        };
        if last {
            self.runtime.deinitialize();
        }
        true
    }

    pub(crate) fn classes(&'static self) -> &'static Classes {
        self.classes.get_or_init(|| Classes::new(self))
    }

    pub(crate) fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        self.runtime.entry().plugin_factory()
    }

    pub(crate) fn descriptor(&self, index: usize) -> Option<PluginDescriptor> {
        self.plugin_factory()?
            .plugin_descriptor(u32::try_from(index).ok()?)
    }

    pub(crate) fn presets(&self) -> &'static [PresetDescriptor] {
        self.runtime.entry().presets()
    }

    pub(crate) fn retain_instance(&self) {
        self.runtime.retain_instance();
    }

    pub(crate) fn release_instance(&self) {
        self.runtime.release_instance();
    }

    pub(crate) fn remember_shape(&self, index: usize, shape: ControllerShape) {
        let mut state = self.state.lock();
        if state.shapes.len() <= index {
            state.shapes.resize(index + 1, None);
        }
        state.shapes[index] = Some(shape);
    }

    pub(crate) fn shape(&self, index: usize) -> Option<ControllerShape> {
        self.state.lock().shapes.get(index).copied().flatten()
    }
}

/// `GetPluginFactory`.
pub fn get_plugin_factory(entry: &'static Vst3Entry) -> *mut c_void {
    guard("vst3 GetPluginFactory", std::ptr::null_mut(), || {
        if !entry.ensure_initialized() {
            return std::ptr::null_mut();
        }
        ComWrapper::new(Factory::new(entry))
            .to_com_ptr::<IPluginFactory>()
            .map_or(std::ptr::null_mut(), |factory| factory.into_raw().cast())
    })
}

/// macOS `bundleEntry`.
pub fn bundle_entry(entry: &'static Vst3Entry) -> bool {
    guard("vst3 bundleEntry", false, || entry.module_entry())
}

/// macOS `bundleExit`.
pub fn bundle_exit(entry: &'static Vst3Entry) -> bool {
    guard("vst3 bundleExit", false, || entry.module_exit())
}

/// Windows `InitDll`.
pub fn init_dll(entry: &'static Vst3Entry) -> bool {
    guard("vst3 InitDll", false, || entry.module_entry())
}

/// Windows `ExitDll`.
pub fn exit_dll(entry: &'static Vst3Entry) -> bool {
    guard("vst3 ExitDll", false, || entry.module_exit())
}

/// Linux `ModuleEntry`.
pub fn module_entry(entry: &'static Vst3Entry) -> bool {
    guard("vst3 ModuleEntry", false, || entry.module_entry())
}

/// Linux `ModuleExit`.
pub fn module_exit(entry: &'static Vst3Entry) -> bool {
    guard("vst3 ModuleExit", false, || entry.module_exit())
}
