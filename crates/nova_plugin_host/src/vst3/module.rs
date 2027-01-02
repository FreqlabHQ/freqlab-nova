//! Loading `.vst3` modules, listing their classes and scanning bundles.

use super::*;

/// Modules loaded in this process, by canonical path, in load order. They stay loaded
/// until [`unload_modules`]: unloading a module whose code may still have threads or
/// callbacks around is a classic host crash.
static MODULES: Mutex<Vec<(PathBuf, Arc<ModuleRef>)>> = Mutex::new(Vec::new());

/// One hold on a module loaded through the SDK's `Module`. Instances hold it too; the
/// last release calls the module's exit function and unloads it.
#[derive(Debug)]
struct ModuleRef(*mut NovaVst3Module);

// SAFETY: the shim's module is its class list and the SDK's `Module`, neither changed after
// loading; releasing it is the SDK's shared-pointer release, which any thread may do.
unsafe impl Send for ModuleRef {}
// SAFETY: as above: shared use only reads.
unsafe impl Sync for ModuleRef {}

impl Drop for ModuleRef {
    fn drop(&mut self) {
        // SAFETY: a module `nova_vst3_module_load` returned, released once.
        unsafe { nova_vst3_module_free(self.0) };
    }
}

/// Releases the modules this process loaded, newest first, so each one's exit function
/// (`ModuleExit`, `bundleExit`, `ExitDll`) runs while the process is still whole. Call it
/// at shutdown, after the instances are gone: a module stays loaded while an instance or
/// a [`Vst3Module`] holds it. A later [`Vst3Module::load`] loads the module afresh.
///
/// Without it the exit functions never run: modules survive that, but their own shutdown
/// is left undone.
pub fn unload_modules() {
    let loaded = std::mem::take(&mut *MODULES.lock().unwrap_or_else(|poison| poison.into_inner()));
    for module in loaded.into_iter().rev() {
        drop(module);
    }
}

/// A loaded `.vst3` module.
#[derive(Debug, Clone)]
pub struct Vst3Module {
    module: Arc<ModuleRef>,
    path: PathBuf,
}

/// An audio-module class a module offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3ClassInfo {
    /// The 16-byte class ID.
    pub cid: [u8; 16],
    /// Display name.
    pub name: String,
    /// Vendor name (the class's, or else the factory's).
    pub vendor: String,
    /// Version string.
    pub version: String,
    /// `Fx`, `Instrument`, `Synth`, `Dynamics`...
    pub subcategories: Vec<String>,
    /// The VST 3 SDK version the plugin was built with (`VST 3.7.9`...).
    pub sdk_version: String,
}

impl Vst3ClassInfo {
    /// The class ID as 32 hex digits: the plugin ID this crate uses for VST3.
    pub fn id(&self) -> String {
        self.cid.iter().map(|b| format!("{b:02X}")).collect()
    }

    /// Whether its subcategories include `Instrument`.
    pub fn is_instrument(&self) -> bool {
        self.subcategories.iter().any(|c| c == "Instrument")
    }

    /// A [`PluginDescription`] (format VST3).
    pub fn to_description(
        &self,
        path: &Path,
        index: u32,
        ports: Option<PortSummary>,
    ) -> PluginDescription {
        let mut features = vec![
            if self.is_instrument() {
                "instrument"
            } else {
                "audio-effect"
            }
            .to_owned(),
        ];
        features.extend(self.subcategories.iter().map(|c| c.to_lowercase()));
        PluginDescription {
            format: PluginFormat::Vst3,
            id: self.id(),
            name: self.name.clone(),
            vendor: self.vendor.clone(),
            version: self.version.clone(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features,
            path: path.to_path_buf(),
            index,
            clap_version: String::new(),
            modified: modified_time(path),
            ports,
        }
    }
}

pub(super) fn parse_cid(id: &str) -> Option<[u8; 16]> {
    if id.len() != 32 {
        return None;
    }
    let mut cid = [0_u8; 16];
    for (index, byte) in cid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(id.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(cid)
}

impl Vst3Module {
    /// Loads a `.vst3` bundle (or returns the copy already loaded).
    ///
    /// # Errors
    ///
    /// [`ScanError::NotAPlugin`] if the path doesn't exist; [`ScanError::Load`] if the
    /// bundle's binary can't be loaded or its entry points fail (the message says why).
    pub fn load(path: &Path) -> Result<Self, ScanError> {
        let canonical = std::fs::canonicalize(path).map_err(|_| ScanError::NotAPlugin {
            path: path.to_path_buf(),
        })?;
        let mut modules = MODULES.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some((_, module)) = modules.iter().find(|(known, _)| *known == canonical) {
            return Ok(Self {
                module: Arc::clone(module),
                path: canonical,
            });
        }
        let text = CString::new(canonical.to_string_lossy().as_bytes()).map_err(|_| {
            ScanError::NotAPlugin {
                path: canonical.clone(),
            }
        })?;
        let mut error = [0 as c_char; 512];
        // SAFETY: valid strings; loading runs the module's code (the documented risk).
        let raw =
            unsafe { nova_vst3_module_load(text.as_ptr(), error.as_mut_ptr(), error.len() as i32) };
        if raw.is_null() {
            return Err(ScanError::Load {
                message: fixed_text(&error),
            });
        }
        let module = Arc::new(ModuleRef(raw));
        modules.push((canonical.clone(), Arc::clone(&module)));
        Ok(Self {
            module,
            path: canonical,
        })
    }

    pub(super) fn raw(&self) -> *mut NovaVst3Module {
        self.module.0
    }

    /// The bundle's canonical path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The audio-module classes (plugins) in the module.
    pub fn classes(&self) -> Vec<Vst3ClassInfo> {
        // SAFETY: a loaded module.
        let count = unsafe { nova_vst3_class_count(self.raw()) };
        (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the shim to fill.
                let mut info: NovaVst3ClassInfo = unsafe { std::mem::zeroed() };
                // SAFETY: a module that stays loaded while `self` lives; `info` is a local the shim
                // fills during the call.
                unsafe { nova_vst3_class_info(self.raw(), index, &mut info) }.then(|| {
                    Vst3ClassInfo {
                        cid: info.cid,
                        name: fixed_text(&info.name),
                        vendor: fixed_text(&info.vendor),
                        version: fixed_text(&info.version),
                        subcategories: fixed_text(&info.subcategories)
                            .split('|')
                            .filter(|c| !c.is_empty())
                            .map(str::to_owned)
                            .collect(),
                        sdk_version: fixed_text(&info.sdk_version),
                    }
                })
            })
            .collect()
    }
}

/// Scans a `.vst3` bundle; with `instantiate`, each class is created to learn its buses.
///
/// # Errors
///
/// As [`Vst3Module::load`]. A class that fails to instantiate is listed without ports.
pub fn scan_bundle(path: &Path, instantiate: bool) -> Result<Vec<PluginDescription>, ScanError> {
    let module = Vst3Module::load(path)?;
    Ok(module
        .classes()
        .iter()
        .enumerate()
        .map(|(index, class)| {
            let ports = instantiate
                .then(|| {
                    let created = Vst3Instance::new(&module, class);
                    crate::scan::created_for_ports(path, &class.name, created)
                })
                .flatten()
                .map(|instance| {
                    let (note_inputs, note_outputs) = (
                        instance.event_buses(true).len() as u32,
                        instance.event_buses(false).len() as u32,
                    );
                    PortSummary {
                        audio_inputs: instance.bus_channels(true),
                        audio_outputs: instance.bus_channels(false),
                        note_inputs,
                        note_outputs,
                        note_dialects_in: dialects(note_inputs),
                        note_dialects_out: dialects(note_outputs),
                        params: instance.params().len() as u32,
                        has_gui: instance.has_gui(),
                        has_state: true,
                    }
                });
            class.to_description(path, index as u32, ports)
        })
        .collect())
}

/// The note dialects of a plugin with `buses` event buses one way: VST3's notes are CLAP's
/// (note IDs and per-note expressions), and MIDI 1.0 reaches it too (controllers through
/// `IMidiMapping`). MIDI 2.0 is the host's to translate.
fn dialects(buses: u32) -> u32 {
    use clap_sys::ext::note_ports::{CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI};
    if buses > 0 {
        CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI
    } else {
        0
    }
}
