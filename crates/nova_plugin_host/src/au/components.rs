//! Describing, finding and registering Audio Unit components: the system registry,
//! `.component` bundles (read without running their code) and scanning.

use super::*;

/// An Audio Unit's identity: type, subtype and manufacturer codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AuDescription {
    /// `aufx` (effect), `aumu` (instrument), `aumf` (music effect), `aumi` (MIDI processor),
    /// `augn` (generator).
    pub kind: u32,
    /// The subtype code, the vendor's own for this unit (`NvGn`).
    pub subtype: u32,
    /// The manufacturer code (`Frql`).
    pub manufacturer: u32,
}

impl AuDescription {
    /// From the three codes as text (`"aufx"`, `"NvGn"`, `"Frql"`).
    pub fn new(kind: &str, subtype: &str, manufacturer: &str) -> Option<Self> {
        let code = |text: &str| -> Option<u32> {
            let bytes: [u8; 4] = text.as_bytes().try_into().ok()?;
            Some(u32::from_be_bytes(bytes))
        };
        Some(Self {
            kind: code(kind)?,
            subtype: code(subtype)?,
            manufacturer: code(manufacturer)?,
        })
    }

    /// `type:subtype:manufacturer`, the plugin ID this crate uses for AUs.
    pub fn id(&self) -> String {
        format!(
            "{}:{}:{}",
            fourcc_text(self.kind),
            fourcc_text(self.subtype),
            fourcc_text(self.manufacturer)
        )
    }

    /// Parses [`id`](Self::id).
    pub fn from_id(id: &str) -> Option<Self> {
        let mut parts = id.split(':');
        let description = Self::new(parts.next()?, parts.next()?, parts.next()?)?;
        parts.next().is_none().then_some(description)
    }

    /// Whether it is an instrument (`aumu`).
    pub fn is_instrument(&self) -> bool {
        self.kind == fourcc(b"aumu")
    }

    /// Whether it takes MIDI (instruments, music effects, MIDI processors).
    pub fn takes_midi(&self) -> bool {
        [fourcc(b"aumu"), fourcc(b"aumf"), fourcc(b"aumi")].contains(&self.kind)
    }

    pub(super) fn raw(&self) -> AudioComponentDescription {
        AudioComponentDescription {
            componentType: self.kind,
            componentSubType: self.subtype,
            componentManufacturer: self.manufacturer,
            componentFlags: 0,
            componentFlagsMask: 0,
        }
    }

    fn from_raw(raw: &AudioComponentDescription) -> Self {
        Self {
            kind: raw.componentType,
            subtype: raw.componentSubType,
            manufacturer: raw.componentManufacturer,
        }
    }

    fn features(&self) -> Vec<String> {
        let kind = match &self.kind.to_be_bytes() {
            b"aumu" => "instrument",
            b"aufx" | b"aumf" => "audio-effect",
            b"aumi" => "note-effect",
            b"augn" => "instrument",
            _ => "audio-effect",
        };
        vec![kind.to_owned()]
    }
}

/// A component, as the registry or a bundle's Info.plist describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuComponentInfo {
    /// The component's codes.
    pub description: AuDescription,
    /// `"Manufacturer: Name"` as Audio Units name themselves.
    pub full_name: String,
    /// Version as Audio Units encode it: `0xMMMMmmbb` (major, minor, bug-fix).
    pub version: u32,
    /// The bundle, when read from one.
    pub path: Option<PathBuf>,
    /// The factory function's symbol name, from a bundle's Info.plist.
    pub factory_function: Option<String>,
    /// Info.plist tags (`Effects`, `Synthesizer`...); empty from the registry.
    pub tags: Vec<String>,
    /// The registry's `componentFlags` (`kAudioComponentFlag_*`); 0 when read from a bundle.
    pub flags: u32,
}

impl AuComponentInfo {
    /// Whether the unit is built on the version 3 API (`kAudioComponentFlag_IsV3AudioUnit`):
    /// an app extension, hosted through AudioToolbox's v2 bridge.
    pub fn is_v3(&self) -> bool {
        self.flags & kAudioComponentFlag_IsV3AudioUnit != 0
    }

    /// Whether the unit must be created asynchronously
    /// (`kAudioComponentFlag_RequiresAsyncInstantiation`), as v3 units with views must.
    pub fn requires_async_instantiation(&self) -> bool {
        self.flags & kAudioComponentFlag_RequiresAsyncInstantiation != 0
    }

    /// Whether a v3 unit may be loaded into the host's process
    /// (`kAudioComponentFlag_CanLoadInProcess`); others run in their extension's process.
    pub fn can_load_in_process(&self) -> bool {
        self.flags & kAudioComponentFlag_CanLoadInProcess != 0
    }

    /// `(vendor, name)` from `"Vendor: Name"`.
    pub fn vendor_and_name(&self) -> (String, String) {
        match self.full_name.split_once(':') {
            Some((vendor, name)) => (vendor.trim().to_owned(), name.trim().to_owned()),
            None => (String::new(), self.full_name.clone()),
        }
    }

    /// A [`PluginDescription`] (format AU, ID `type:subtype:manufacturer`).
    pub fn to_description(&self, ports: Option<PortSummary>) -> PluginDescription {
        let (vendor, name) = self.vendor_and_name();
        let version = self.version;
        PluginDescription {
            format: PluginFormat::Au,
            id: self.description.id(),
            name,
            vendor,
            version: format!(
                "{}.{}.{}",
                version >> 16,
                (version >> 8) & 0xff,
                version & 0xff
            ),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: self.description.features(),
            path: self.path.clone().unwrap_or_default(),
            index: 0,
            clap_version: String::new(),
            modified: self.path.as_deref().and_then(modified_time),
            ports,
        }
    }
}

/// The Audio Unit folders (`~/Library/Audio/Plug-Ins/Components`, `/Library/...`).
pub fn default_search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join("Library/Audio/Plug-Ins/Components"));
    }
    paths.push(PathBuf::from("/Library/Audio/Plug-Ins/Components"));
    paths
}

const KINDS: [&[u8; 4]; 5] = [b"aufx", b"aumu", b"aumf", b"aumi", b"augn"];

/// Every effect, instrument, music effect, MIDI processor and generator in the system's
/// component registry (also those registered for this process).
pub fn registered_components() -> Vec<AuComponentInfo> {
    let mut found = Vec::new();
    for kind in KINDS {
        let wanted = AudioComponentDescription {
            componentType: fourcc(kind),
            ..AudioComponentDescription::default()
        };
        let mut component = ptr::null_mut();
        loop {
            // SAFETY: a valid description; null starts the search.
            component = unsafe { AudioComponentFindNext(component, &wanted) };
            if component.is_null() {
                break;
            }
            if let Some(info) = component_info(component) {
                found.push(info);
            }
        }
    }
    found
}

/// Every version 3 Audio Unit in the registry, of any type (app extensions; macOS also
/// ships its speech synthesizers, type `ausp`, as v3 units).
pub fn v3_components() -> Vec<AuComponentInfo> {
    let any = AudioComponentDescription::default();
    let mut found = Vec::new();
    let mut component = ptr::null_mut();
    loop {
        // SAFETY: a valid (all-wildcard) description; null starts the search.
        component = unsafe { AudioComponentFindNext(component, &any) };
        if component.is_null() {
            break;
        }
        if let Some(info) = component_info(component).filter(AuComponentInfo::is_v3) {
            found.push(info);
        }
    }
    found
}

pub(super) fn component_info(component: AudioComponent) -> Option<AuComponentInfo> {
    let mut raw = AudioComponentDescription::default();
    // SAFETY: a component from the registry.
    if unsafe { AudioComponentGetDescription(component, &mut raw) } != 0 {
        return None;
    }
    let mut name = ptr::null();
    // SAFETY: a component from the registry; `name` receives an owned string or stays null.
    let full_name = if unsafe { AudioComponentCopyName(component, &mut name) } == 0 {
        // SAFETY: the copied (owned) string, or null; released once read.
        unsafe {
            let text = cf_string(name);
            CFRelease(name);
            text
        }
    } else {
        String::new()
    };
    let mut version = 0;
    // SAFETY: a component from the registry; `version` is a local the call writes.
    unsafe { AudioComponentGetVersion(component, &mut version) };
    Some(AuComponentInfo {
        description: AuDescription::from_raw(&raw),
        full_name,
        version,
        path: None,
        factory_function: None,
        tags: Vec::new(),
        flags: raw.componentFlags,
    })
}

/// The components a `.component` bundle declares, from its Info.plist (no code runs).
///
/// # Errors
///
/// [`ScanError::NotAPlugin`] if the Info.plist can't be read or has no
/// `AudioComponents` array; [`ScanError::BadDescriptor`] if an entry isn't a dictionary
/// or its codes aren't four characters each.
pub fn bundle_components(path: &Path) -> Result<Vec<AuComponentInfo>, ScanError> {
    let info = path.join("Contents").join("Info.plist");
    let value = plist::Value::from_file(&info).map_err(|_| ScanError::NotAPlugin {
        path: path.to_path_buf(),
    })?;
    let components = value
        .as_dictionary()
        .and_then(|dictionary| dictionary.get("AudioComponents"))
        .and_then(plist::Value::as_array)
        .ok_or_else(|| ScanError::NotAPlugin {
            path: path.to_path_buf(),
        })?;
    let mut found = Vec::new();
    for (index, entry) in components.iter().enumerate() {
        let entry = entry
            .as_dictionary()
            .ok_or_else(|| ScanError::BadDescriptor {
                index: index as u32,
                message: "AudioComponents entry isn't a dictionary".into(),
            })?;
        let text = |key: &str| entry.get(key).and_then(plist::Value::as_string);
        let description = AuDescription::new(
            text("type").unwrap_or(""),
            text("subtype").unwrap_or(""),
            text("manufacturer").unwrap_or(""),
        )
        .ok_or_else(|| ScanError::BadDescriptor {
            index: index as u32,
            message: "type, subtype and manufacturer must be four characters".into(),
        })?;
        found.push(AuComponentInfo {
            description,
            full_name: text("name").unwrap_or_default().to_owned(),
            version: entry
                .get("version")
                .and_then(plist::Value::as_unsigned_integer)
                .unwrap_or(0) as u32,
            path: Some(path.to_path_buf()),
            factory_function: text("factoryFunction").map(str::to_owned),
            tags: entry
                .get("tags")
                .and_then(plist::Value::as_array)
                .map(|tags| {
                    tags.iter()
                        .filter_map(plist::Value::as_string)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            flags: 0,
        });
    }
    Ok(found)
}

/// Components registered from bundles for this process: `(bundle, description, component)`.
static REGISTERED: Mutex<Vec<(PathBuf, AuDescription, usize)>> = Mutex::new(Vec::new());

/// Loads a `.component` bundle and registers its components for this process only
/// (`AudioComponentRegister`), as the AU regression hosts do: a build can be hosted
/// without installing it. Runs the bundle's code. Registering again returns the same
/// components.
///
/// Every component's factory is found before any is registered, so a bundle that lacks
/// one registers nothing. A registration the system refuses is an error each time it is
/// asked for; the components registered before it stay registered (there is no call to
/// take them back) and aren't registered twice.
///
/// # Errors
///
/// - As [`bundle_components`], and [`ScanError::NotAPlugin`] if the path doesn't exist.
/// - [`ScanError::Load`] if the bundle's code can't be loaded.
/// - [`ScanError::NoEntry`] if a factory function isn't in the binary.
/// - [`ScanError::InitFailed`] if the system refuses a registration.
pub fn register_bundle(path: &Path) -> Result<Vec<AuDescription>, ScanError> {
    let canonical = std::fs::canonicalize(path).map_err(|_| ScanError::NotAPlugin {
        path: path.to_path_buf(),
    })?;
    let mut registered = REGISTERED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let wanted: Vec<(AuComponentInfo, String)> = bundle_components(&canonical)?
        .into_iter()
        .filter_map(|info| {
            let factory = info.factory_function.clone()?;
            Some((info, factory))
        })
        .collect();
    let is_registered = |registered: &[(PathBuf, AuDescription, usize)], info: &AuComponentInfo| {
        registered.iter().any(|(bundle, description, _)| {
            *bundle == canonical && *description == info.description
        })
    };
    let descriptions = wanted.iter().map(|(info, _)| info.description).collect();
    if wanted
        .iter()
        .all(|(info, _)| is_registered(&registered, info))
    {
        return Ok(descriptions);
    }
    let bundle = LoadedBundle::open(&canonical)?;
    let mut factories = Vec::with_capacity(wanted.len());
    for (info, factory_name) in &wanted {
        let name = CfString::new(factory_name).ok_or(ScanError::NoEntry)?;
        // SAFETY: a loaded bundle and a valid name.
        let factory = unsafe { CFBundleGetFunctionPointerForName(bundle.0, name.0) };
        if factory.is_null() {
            return Err(ScanError::NoEntry);
        }
        // SAFETY: Info.plist names this symbol as the component's factory function.
        let factory: AudioComponentFactoryFunction = unsafe { std::mem::transmute(factory) };
        let display = CfString::new(&info.full_name).ok_or(ScanError::NoEntry)?;
        factories.push((info, factory, display));
    }
    // Components will point into the bundle's code from here on: it stays loaded.
    bundle.keep();
    for (info, factory, display) in factories {
        if is_registered(&registered, info) {
            continue;
        }
        let raw = info.description.raw();
        // SAFETY: valid description, name and factory.
        let component = unsafe { AudioComponentRegister(&raw, display.0, info.version, factory) };
        if component.is_null() {
            return Err(ScanError::InitFailed);
        }
        registered.push((canonical.clone(), info.description, component as usize));
    }
    Ok(descriptions)
}

/// A bundle with its code loaded, released when dropped unless it is [kept](Self::keep).
struct LoadedBundle(CFBundleRef);

impl LoadedBundle {
    fn open(path: &Path) -> Result<Self, ScanError> {
        let bytes = path.to_string_lossy().into_owned();
        // SAFETY: CF calls with valid arguments; the URL is released once the bundle
        // (which may be null) is made from it.
        let bundle = unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(
                ptr::null(),
                bytes.as_ptr(),
                bytes.len() as CFIndex,
                1,
            );
            if url.is_null() {
                return Err(ScanError::NotAPlugin {
                    path: path.to_path_buf(),
                });
            }
            let bundle = CFBundleCreate(ptr::null(), url);
            CFRelease(url);
            bundle
        };
        let load_failed = || ScanError::Load {
            message: format!("couldn't load {}", path.display()),
        };
        if bundle.is_null() {
            return Err(load_failed());
        }
        let bundle = Self(bundle);
        // SAFETY: the bundle made above.
        if unsafe { CFBundleLoadExecutable(bundle.0) } == 0 {
            return Err(load_failed());
        }
        Ok(bundle)
    }

    /// Never releases the bundle: code registered from it must stay loaded.
    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for LoadedBundle {
    fn drop(&mut self) {
        // SAFETY: the bundle this wrapper made and still owns.
        unsafe { CFRelease(self.0) };
    }
}

/// The component with `description` that this process registered, from the bundle
/// registered last when several hold one (two builds of a plugin).
pub(super) fn registered_component(description: &AuDescription) -> Option<AudioComponent> {
    REGISTERED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .rev()
        .find(|(_, registered, _)| registered == description)
        .map(|(_, _, component)| *component as AudioComponent)
}

/// The component with `description` registered from the bundle at `path`, whatever other
/// bundles hold a component of the same codes.
pub(super) fn registered_component_in(
    path: &Path,
    description: &AuDescription,
) -> Option<AudioComponent> {
    let canonical = std::fs::canonicalize(path).ok()?;
    REGISTERED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .find(|(bundle, registered, _)| *bundle == canonical && registered == description)
        .map(|(_, _, component)| *component as AudioComponent)
}

/// Scans a `.component` bundle: its Info.plist, then, with `instantiate`, each
/// component created (registered for this process) to learn its buses and parameters.
///
/// # Errors
///
/// As [`bundle_components`], and with `instantiate` as [`register_bundle`]. A component
/// that fails to instantiate is listed without ports.
pub fn scan_bundle(path: &Path, instantiate: bool) -> Result<Vec<PluginDescription>, ScanError> {
    let components = bundle_components(path)?;
    if instantiate {
        register_bundle(path)?;
    }
    Ok(components
        .iter()
        .map(|info| {
            let ports = instantiate
                .then(|| {
                    let created = AuInstance::from_bundle(path, Some(info.description));
                    crate::scan::created_for_ports(path, &info.full_name, created)
                })
                .flatten()
                .map(|instance| {
                    let (dialects_in, dialects_out) = instance.note_dialects();
                    PortSummary {
                        audio_inputs: instance.bus_channels(true),
                        audio_outputs: instance.bus_channels(false),
                        note_inputs: u32::from(info.description.takes_midi()),
                        note_outputs: instance.midi_outputs().min(1),
                        note_dialects_in: dialects_in,
                        note_dialects_out: dialects_out,
                        params: instance.params().len() as u32,
                        has_gui: instance.has_gui(),
                        has_state: true,
                    }
                });
            info.to_description(ports)
        })
        .collect())
}
