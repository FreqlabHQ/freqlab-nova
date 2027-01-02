//! A fake Pro Tools: loads a built `.aaxplugin` (or takes an entry of the test binary's
//! own), drives its ACF entry points and the interfaces they describe as Pro Tools does
//! (describe, instantiate a component, the automation handshake, chunks, the algorithm
//! over context blocks), and records what the plug-in asked of it. Written against the
//! bindings generated from the local AAX SDK.
//!
//! # Safety
//!
//! The host side of the ACF contract is this module's to keep: every call it makes into
//! a plug-in goes through a vtable or procedure the plug-in handed out, on an object the
//! host still holds a reference to, with pointers to locals or to buffers it owns that
//! outlive the call. The `SAFETY` comments say "the host's side of the contract" for
//! exactly that and add anything a call needs beyond it.

mod chunk;
mod controller;
mod objects;

use std::collections::VecDeque;
use std::ffi::{CString, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nova_aax::sys::*;
use parking_lot::Mutex;

pub(crate) use chunk::Chunk;
use controller::{Controller, ControllerData};
use objects::release_any;
pub(crate) use objects::{Collection, Component, Effect, Field, HostString};

/// A plug-in's release bundle, as `nova build --release -t aax --backend aax=native`
/// leaves it (or in `NOVA_PLUGINS_DIR`). The tests that need one are `#[ignore]`d, so a
/// run that asks for them without the bundle fails here, saying how to build it.
pub(crate) fn bundle(project: &str, name: &str, extension: &str, native: bool) -> PathBuf {
    let root = std::env::var_os("NOVA_PLUGINS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/nova-plugins"),
        PathBuf::from,
    );
    for profile in ["release", "debug"] {
        let dir = root.join(project).join("nova/plugins").join(profile);
        let dir = if native { dir.join("native") } else { dir };
        let path = dir.join(format!("{name}.{extension}"));
        if path.exists() {
            return path;
        }
    }
    panic!(
        "no {}{name}.{extension} of {project}: run `nova build --release -t {target}{backend}` in examples/{project} (the top of tests/pro_tools.rs has the plugin.toml lines AAX needs)",
        if native { "native " } else { "" },
        target = if extension == "aaxplugin" {
            "aax"
        } else {
            extension
        },
        backend = match (native, extension) {
            (true, "aaxplugin") => " --backend aax=native",
            (false, "aaxplugin") | (true, _) => "",
            (false, _) => " --backend vst3=wrapper",
        },
    );
}

fn binary(bundle: &Path) -> PathBuf {
    let name = bundle
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_string();
    if cfg!(target_os = "macos") {
        bundle.join("Contents/MacOS").join(name)
    } else {
        bundle
            .join("Contents/x64")
            .join(format!("{name}.aaxplugin"))
    }
}

/// What an output buffer holds before the plug-in writes it.
pub(crate) const STALE: f32 = 9.0;
/// What the channels after the host's outputs hold.
const CANARY: f32 = -7.0;
const CANARY_CHANNELS: usize = 4;

type RegisterPlugin = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> ACFRESULT;
type HostCall = unsafe extern "system" fn(*mut c_void) -> ACFRESULT;
type SdkVersion = unsafe extern "system" fn(*mut acfUInt64) -> ACFRESULT;
type CreateProc = unsafe extern "C" fn() -> *mut c_void;

/// One plug-in is loaded at a time: they share their binary's process-wide state (the
/// live-object count), which a test checks.
static LOADED: Mutex<()> = Mutex::new(());

/// Where a plug-in's ACF entry points are.
enum Binary {
    /// A built bundle's library, by its exported symbols.
    Bundle(libloading::Library),
    /// An entry in this test binary: what the export macro's functions forward to.
    InProcess(&'static nova_aax::AaxEntry),
}

impl Binary {
    fn host_call(&self, symbol: &[u8], host: *mut c_void) -> ACFRESULT {
        match self {
            // SAFETY: a Nova AAX binary exports these with this signature, and `host` is
            // this module's live host object.
            Self::Bundle(library) => unsafe {
                let call: libloading::Symbol<HostCall> = library.get(symbol).unwrap();
                call(host)
            },
            Self::InProcess(entry) => match symbol {
                b"ACFStartup" => nova_aax::__private::startup(entry, host),
                b"ACFShutdown" => nova_aax::__private::shutdown(entry, host),
                b"ACFCanUnloadNow" => nova_aax::__private::can_unload_now(host),
                _ => unreachable!("not a host call"),
            },
        }
    }

    fn register(&self, host: *mut c_void, definition: &mut *mut c_void) -> ACFRESULT {
        match self {
            // SAFETY: the exported symbol has this signature; `host` is the live host
            // object and `definition` a valid out pointer.
            Self::Bundle(library) => unsafe {
                let register: libloading::Symbol<RegisterPlugin> =
                    library.get(b"ACFRegisterPlugin").unwrap();
                register(host, definition)
            },
            // SAFETY: as above, for the function the export forwards to.
            Self::InProcess(entry) => unsafe {
                nova_aax::__private::register_plugin(entry, host, definition)
            },
        }
    }

    fn sdk_version(&self) -> (ACFRESULT, u64) {
        let mut version = 0;
        let result = match self {
            // SAFETY: the exported symbol has this signature; `version` is a local.
            Self::Bundle(library) => unsafe {
                let call: libloading::Symbol<SdkVersion> =
                    library.get(b"ACFGetSDKVersion").unwrap();
                call(&mut version)
            },
            // SAFETY: `version` is a local.
            Self::InProcess(_) => unsafe { nova_aax::__private::sdk_version(&mut version) },
        };
        (result, version)
    }
}

/// How the fake host behaves where real hosts differ.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HostConfig {
    /// Aux output stems a component may add before the host refuses the next.
    pub(crate) aux_stems_accepted: usize,
    /// How many blocks after it is posted a data-in packet reaches the algorithm: Pro
    /// Tools posts values ahead of their audio and delivers the packets in time with it.
    /// `None`: packets are never delivered.
    pub(crate) packet_delay: Option<usize>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            aux_stems_accepted: usize::MAX,
            packet_delay: Some(0),
        }
    }
}

/// A loaded plug-in binary and what it described.
pub(crate) struct Plugin {
    binary: Binary,
    host: *mut c_void,
    config: HostConfig,
    pub(crate) collection: Collection,
    _loaded: parking_lot::MutexGuard<'static, ()>,
}

impl Plugin {
    pub(crate) fn load(bundle: &Path) -> Self {
        let loaded = LOADED.lock();
        // SAFETY: a Nova plug-in binary built for this test; loading it runs no code of
        // its own.
        let library =
            unsafe { libloading::Library::new(binary(bundle)) }.expect("load the plug-in");
        Self::describe(Binary::Bundle(library), HostConfig::default(), loaded)
    }

    /// A plug-in whose entry is in this test binary, described to a host configured as
    /// `config`.
    pub(crate) fn in_process(entry: &'static nova_aax::AaxEntry, config: HostConfig) -> Self {
        Self::describe(Binary::InProcess(entry), config, LOADED.lock())
    }

    fn describe(
        binary: Binary,
        config: HostConfig,
        loaded: parking_lot::MutexGuard<'static, ()>,
    ) -> Self {
        let host = objects::new_host(config);
        assert_eq!(binary.host_call(b"ACFStartup", host), ACF_OK, "ACFStartup");
        let mut definition = std::ptr::null_mut();
        assert_eq!(
            binary.register(host, &mut definition),
            ACF_OK,
            "ACFRegisterPlugin"
        );
        assert!(!definition.is_null());
        let collection = objects::collection_of(definition);
        release_any(definition);
        Self {
            binary,
            host,
            config,
            collection,
            _loaded: loaded,
        }
    }

    pub(crate) fn sdk_version(&self) -> u64 {
        let (result, version) = self.binary.sdk_version();
        assert_eq!(result, AAX_SUCCESS);
        version
    }

    /// What `ACFCanUnloadNow` answers: `ACF_OK` once nothing of the binary is alive.
    pub(crate) fn can_unload_now(&self) -> ACFRESULT {
        self.binary.host_call(b"ACFCanUnloadNow", self.host)
    }

    /// The index of effect `id`'s stereo component.
    pub(crate) fn stereo(&self, id: &str) -> usize {
        self.effect(id)
            .components
            .iter()
            .position(|component| {
                component.properties.get(AAX_eProperty_OutputStemFormat)
                    == Some(i64::from(AAX_eStemFormat_Stereo))
            })
            .expect("a stereo component")
    }

    pub(crate) fn effect(&self, id: &str) -> &Effect {
        self.collection
            .effects
            .iter()
            .find(|effect| effect.id == id)
            .unwrap_or_else(|| panic!("no effect {id}"))
    }

    /// Instantiates component `stem` of effect `id` as Pro Tools does: the data model
    /// through its create procedure, initialised with a controller for that component.
    pub(crate) fn instantiate(&self, id: &str, stem: usize, options: Options) -> Instance {
        match self.try_instantiate(id, stem, options) {
            Ok(instance) => instance,
            Err(result) => panic!("Initialize answered {result}"),
        }
    }

    /// [`instantiate`](Self::instantiate), with what `Initialize` answered when it failed.
    pub(crate) fn try_instantiate(
        &self,
        id: &str,
        stem: usize,
        options: Options,
    ) -> Result<Instance, AAX_Result> {
        let effect = self.effect(id).clone();
        let component = effect.components[stem].clone();
        let create = effect
            .proc(kAAX_ProcPtrID_Create_EffectParameters)
            .expect("a data model create procedure");
        // SAFETY: the plug-in registered a create procedure of this type.
        let create: CreateProc = unsafe { std::mem::transmute(create) };
        // SAFETY: the host's side of the contract.
        let model = unsafe { create() };
        assert!(
            !model.is_null(),
            "the data model create procedure returned null"
        );
        let mut parameters: *mut c_void = std::ptr::null_mut();
        // SAFETY: the object the create procedure returned, checked for null.
        unsafe {
            objects::query_interface_any(model, &IID_IAAXEffectParametersV4, &mut parameters)
        };
        assert!(!parameters.is_null(), "the data model answers V4");
        release_any(model);
        let state = Arc::new(Mutex::new(HostState {
            packet_delay: self.config.packet_delay,
            ..HostState::default()
        }));
        let controller = Controller::create(ControllerData {
            effect_id: id.to_string(),
            sample_rate: options.sample_rate,
            stems: (
                component
                    .properties
                    .get(AAX_eProperty_InputStemFormat)
                    .unwrap_or(0) as u32,
                component
                    .properties
                    .get(AAX_eProperty_OutputStemFormat)
                    .unwrap_or(0) as u32,
            ),
            audiosuite: options.audiosuite,
            model: parameters,
            state: state.clone(),
        });
        let mut instance = Instance {
            model: parameters,
            controller,
            state,
            component,
            effect,
            slots: Vec::new(),
            blocks: Vec::new(),
            meters: Vec::new(),
            buffer_length: 0,
            sidechain_index: 0,
        };
        let result =
            // SAFETY: the host's side of the contract.
            unsafe { (instance.vtbl().Initialize)(instance.model, instance.controller.cast()) };
        if result != AAX_SUCCESS {
            return Err(result);
        }
        instance.build_context();
        Ok(instance)
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.binary.host_call(b"ACFShutdown", self.host);
        release_any(self.host);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Options {
    pub(crate) sample_rate: f32,
    pub(crate) audiosuite: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sample_rate: 48_000.0,
            audiosuite: false,
        }
    }
}

/// One automation call the plug-in made.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Automation {
    Register(String),
    Unregister(String),
    Touch(String),
    Release(String),
    Request(String, f64),
    Current(String, f64),
}

/// A data-in packet the plug-in posted, and the block it reaches the algorithm with.
#[derive(Debug, Clone)]
pub(crate) struct Packet {
    pub(crate) field: AAX_CFieldIndex,
    pub(crate) payload: Vec<u8>,
    due: Option<usize>,
}

/// What the host's controller and automation delegate recorded.
#[derive(Debug, Default)]
pub(crate) struct HostState {
    pub(crate) automation: Vec<Automation>,
    /// Set requests the host still has to answer.
    pending: VecDeque<(String, f64)>,
    pub(crate) latency: Option<i32>,
    /// Every packet posted, in order.
    pub(crate) packets: Vec<Packet>,
    /// Blocks rendered so far.
    blocks: usize,
    packet_delay: Option<usize>,
    /// Notifications the plug-in sent: their type and payload.
    pub(crate) notifications: Vec<(AAX_CTypeID, Vec<u8>)>,
}

impl HostState {
    /// Records a packet posted now.
    pub(crate) fn post(&mut self, field: AAX_CFieldIndex, payload: Vec<u8>) {
        let due = self.packet_delay.map(|delay| self.blocks + delay);
        self.packets.push(Packet {
            field,
            payload,
            due,
        });
    }

    /// The latest packet of `field` due by the current block: what a buffered port holds.
    fn delivered(&self, field: AAX_CFieldIndex) -> Option<&[u8]> {
        self.packets
            .iter()
            .rev()
            .find(|packet| {
                packet.field == field && packet.due.is_some_and(|due| due <= self.blocks)
            })
            .map(|packet| packet.payload.as_slice())
    }
}

/// One parameter as the data model describes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParamDesc {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) short_name: String,
    pub(crate) steps: i32,
    pub(crate) automatable: bool,
    pub(crate) default: f64,
    pub(crate) value: f64,
    pub(crate) text: String,
}

/// An instantiated plug-in: its data model, the controller the host gave it, and the
/// algorithm's context block.
pub(crate) struct Instance {
    model: *mut c_void,
    controller: *mut c_void,
    pub(crate) state: Arc<Mutex<HostState>>,
    pub(crate) component: Component,
    pub(crate) effect: Effect,
    /// The context block: one pointer-sized slot per field.
    slots: Vec<usize>,
    /// Backing storage the slots point into.
    blocks: Vec<Vec<u64>>,
    meters: Vec<f32>,
    buffer_length: i32,
    sidechain_index: i32,
}

// SAFETY: what an instance points at are the plug-in's data model and the host's
// controller, which ACF lets any thread call that is the only one doing so, and buffers
// it owns. The tests move an instance to the thread that renders it.
unsafe impl Send for Instance {}

impl Instance {
    pub(crate) fn vtbl(&self) -> &'static AAX_IACFEffectParameters_V4Vtbl {
        // SAFETY: the pointer came from `QueryInterface` for the V4 data model interface,
        // so it points at a pointer to that vtable, which is static.
        unsafe { &**self.model.cast::<*const AAX_IACFEffectParameters_V4Vtbl>() }
    }

    pub(crate) fn model(&self) -> *mut c_void {
        self.model
    }

    /// `Initialize` once more, with the controller the instance already has: what a
    /// host must not do.
    pub(crate) fn initialize_again(&mut self) -> AAX_Result {
        // SAFETY: the host's side of the contract: the live data model and controller.
        unsafe { (self.vtbl().Initialize)(self.model, self.controller.cast()) }
    }

    /// The context block, its private data reset by the data model as Pro Tools does.
    fn build_context(&mut self) {
        let size = self
            .component
            .fields
            .iter()
            .map(|(index, _)| *index as usize + 1)
            .max()
            .unwrap_or(0);
        assert_eq!(
            size,
            self.component.fields.len(),
            "the context's fields have no gaps"
        );
        self.slots = vec![0; size];
        let meter_count = self
            .component
            .fields
            .iter()
            .find_map(|(_, field)| match field {
                Field::Meters { ids } => Some(ids.len()),
                _ => None,
            })
            .unwrap_or(0);
        self.meters = vec![0.0; meter_count];
        for (index, field) in self.component.fields.clone() {
            let words = match field {
                Field::Private { size } => (size as usize).div_ceil(8).max(1),
                Field::DataIn { size } => (size as usize).div_ceil(8).max(1),
                _ => 1,
            };
            self.blocks.push(vec![0; words]);
            let block = self.blocks.last_mut().unwrap().as_mut_ptr();
            if let Field::Private { size } = field {
                // SAFETY: the host's side of the contract.
                let result = unsafe {
                    (self.vtbl().ResetFieldData)(self.model, index, block.cast(), size as u32)
                };
                assert_eq!(result, AAX_SUCCESS, "ResetFieldData {index}");
            }
            self.slots[index as usize] = block as usize;
        }
    }

    /// Answers the plug-in's pending set requests as Pro Tools does, then lets it
    /// generate its coefficients.
    pub(crate) fn answer_requests(&mut self) {
        loop {
            let next = self.state.lock().pending.pop_front();
            let Some((id, value)) = next else {
                break;
            };
            let id = CString::new(id).unwrap();
            // SAFETY: the host's side of the contract.
            let result = unsafe {
                (self.vtbl().UpdateParameterNormalizedValue)(
                    self.model,
                    id.as_ptr(),
                    value,
                    AAX_eUpdateSource_Parameter,
                )
            };
            assert_eq!(result, AAX_SUCCESS, "UpdateParameterNormalizedValue");
        }
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().GenerateCoefficients)(self.model) };
    }

    pub(crate) fn timer(&mut self) {
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().TimerWakeup)(self.model) };
        self.answer_requests();
    }

    pub(crate) fn param_count(&self) -> i32 {
        let mut count = 0;
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().GetNumberOfParameters)(self.model, &mut count) };
        count
    }

    pub(crate) fn string_call(
        &self,
        call: impl FnOnce(*mut AAX_IString) -> AAX_Result,
    ) -> Option<String> {
        let mut string = HostString::new("");
        (call(string.as_raw()) == AAX_SUCCESS).then(|| string.text())
    }

    pub(crate) fn params(&self) -> Vec<ParamDesc> {
        let vtbl = self.vtbl();
        (0..self.param_count())
            .map(|index| {
                let id = self
                    // SAFETY: the host's side of the contract.
                    .string_call(|out| unsafe {
                        (vtbl.GetParameterIDFromIndex)(self.model, index, out)
                    })
                    .unwrap();
                let c_id = CString::new(id.clone()).unwrap();
                let name = self
                    // SAFETY: the host's side of the contract.
                    .string_call(|out| unsafe {
                        (vtbl.GetParameterName)(self.model, c_id.as_ptr(), out)
                    })
                    .unwrap();
                let short_name = self
                    // SAFETY: the host's side of the contract.
                    .string_call(|out| unsafe {
                        (vtbl.GetParameterNameOfLength)(self.model, c_id.as_ptr(), out, 4)
                    })
                    .unwrap();
                let text = self
                    // SAFETY: the host's side of the contract.
                    .string_call(|out| unsafe {
                        (vtbl.GetParameterValueString)(self.model, c_id.as_ptr(), out, 31)
                    })
                    .unwrap_or_default();
                let (mut steps, mut automatable, mut default, mut value) = (0, 0, 0.0, 0.0);
                // SAFETY: the host's side of the contract.
                unsafe {
                    (vtbl.GetParameterNumberOfSteps)(self.model, c_id.as_ptr(), &mut steps);
                    (vtbl.GetParameterIsAutomatable)(self.model, c_id.as_ptr(), &mut automatable);
                    (vtbl.GetParameterDefaultNormalizedValue)(
                        self.model,
                        c_id.as_ptr(),
                        &mut default,
                    );
                    (vtbl.GetParameterNormalizedValue)(self.model, c_id.as_ptr(), &mut value);
                }
                ParamDesc {
                    id,
                    name,
                    short_name,
                    steps,
                    automatable: automatable != 0,
                    default,
                    value,
                    text,
                }
            })
            .collect()
    }

    pub(crate) fn master_bypass(&self) -> String {
        // SAFETY: the host's side of the contract.
        self.string_call(|out| unsafe { (self.vtbl().GetMasterBypassParameter)(self.model, out) })
            .unwrap()
    }

    /// A value through the data model (as a control surface or the GUI sets it): the
    /// plug-in asks the host, which answers.
    pub(crate) fn set_param(&mut self, id: &str, normalized: f64) {
        let c_id = CString::new(id).unwrap();
        // SAFETY: the host's side of the contract.
        let result = unsafe {
            (self.vtbl().SetParameterNormalizedValue)(self.model, c_id.as_ptr(), normalized)
        };
        assert_eq!(result, AAX_SUCCESS, "SetParameterNormalizedValue {id}");
        self.answer_requests();
    }

    /// A value from automation playback: the host updates the data model directly.
    pub(crate) fn automate(&mut self, id: &str, normalized: f64) {
        let c_id = CString::new(id).unwrap();
        // SAFETY: the host's side of the contract.
        let result = unsafe {
            (self.vtbl().UpdateParameterNormalizedValue)(
                self.model,
                c_id.as_ptr(),
                normalized,
                AAX_eUpdateSource_Parameter,
            )
        };
        assert_eq!(result, AAX_SUCCESS, "UpdateParameterNormalizedValue {id}");
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().GenerateCoefficients)(self.model) };
    }

    /// `GenerateCoefficients` alone, as the host calls it after a batch of updates.
    pub(crate) fn generate_coefficients(&mut self) {
        // SAFETY: the host's side of the contract.
        let result = unsafe { (self.vtbl().GenerateCoefficients)(self.model) };
        assert_eq!(result, AAX_SUCCESS, "GenerateCoefficients");
    }

    /// A notification from the host, with `payload` as its data.
    pub(crate) fn notify(&mut self, kind: AAX_CTypeID, payload: &[u8]) -> AAX_Result {
        // SAFETY: the host's side of the contract: `payload` is readable for the call.
        unsafe {
            (self.vtbl().NotificationReceived)(
                self.model,
                kind,
                payload.as_ptr().cast(),
                payload.len() as u32,
            )
        }
    }

    pub(crate) fn param_value(&self, id: &str) -> f64 {
        let c_id = CString::new(id).unwrap();
        let mut value = 0.0;
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().GetParameterNormalizedValue)(self.model, c_id.as_ptr(), &mut value) };
        value
    }

    pub(crate) fn text_to_value(&self, id: &str, text: &str) -> Option<f64> {
        let c_id = CString::new(id).unwrap();
        let mut string = HostString::new(text);
        let mut value = 0.0;
        // SAFETY: the host's side of the contract.
        let result = unsafe {
            (self.vtbl().GetParameterValueFromString)(
                self.model,
                c_id.as_ptr(),
                &mut value,
                string.as_raw(),
            )
        };
        (result == AAX_SUCCESS).then_some(value)
    }

    pub(crate) fn value_to_text(&self, id: &str, normalized: f64) -> Option<String> {
        let c_id = CString::new(id).unwrap();
        // SAFETY: the host's side of the contract.
        self.string_call(|out| unsafe {
            (self.vtbl().GetParameterStringFromValue)(
                self.model,
                c_id.as_ptr(),
                normalized,
                out,
                31,
            )
        })
    }

    pub(crate) fn changes(&self) -> i32 {
        let mut changes = 0;
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().GetNumberOfChanges)(self.model, &mut changes) };
        changes
    }

    /// The display range of a response curve: `[x_min, x_max, y_min, y_max]`.
    pub(crate) fn curve_display_range(&self, curve: AAX_CTypeID) -> Result<[f32; 4], AAX_Result> {
        let mut range = [f32::NAN; 4];
        let [x_min, x_max, y_min, y_max] = range.each_mut().map(std::ptr::from_mut);
        // SAFETY: the host's side of the contract: four writable floats.
        let result = unsafe {
            (self.vtbl().GetCurveDataDisplayRange)(self.model, curve, x_min, x_max, y_min, y_max)
        };
        if result == AAX_SUCCESS {
            Ok(range)
        } else {
            Err(result)
        }
    }

    /// The ID of the plug-in's one chunk.
    pub(crate) fn chunk_id(&self) -> AAX_CTypeID {
        let vtbl = self.vtbl();
        let (mut count, mut id) = (0, 0);
        // SAFETY: the host's side of the contract.
        unsafe {
            assert_eq!(
                (vtbl.GetNumberOfChunks)(self.model, &mut count),
                AAX_SUCCESS
            );
            assert_eq!(count, 1, "one chunk");
            assert_eq!(
                (vtbl.GetChunkIDFromIndex)(self.model, 0, &mut id),
                AAX_SUCCESS
            );
        }
        id
    }

    /// `GetChunkSize`: the size the host then allocates a chunk for.
    pub(crate) fn chunk_size(&self) -> Result<usize, AAX_Result> {
        let mut size = 0u32;
        // SAFETY: the host's side of the contract.
        let result = unsafe { (self.vtbl().GetChunkSize)(self.model, self.chunk_id(), &mut size) };
        (result == AAX_SUCCESS)
            .then_some(size as usize)
            .ok_or(result)
    }

    /// `GetChunk` into a chunk allocated for `capacity` bytes of data. Whatever the
    /// plug-in answers, it must not have written past them.
    pub(crate) fn get_chunk(&self, capacity: usize) -> Result<Vec<u8>, AAX_Result> {
        let id = self.chunk_id();
        let mut chunk = Chunk::new(id, capacity);
        // SAFETY: the host's side of the contract: the chunk has room for `capacity`
        // bytes of data.
        let result = unsafe { (self.vtbl().GetChunk)(self.model, id, chunk.as_mut_ptr()) };
        assert!(
            chunk.canary_is_intact(),
            "GetChunk wrote past the {capacity} bytes the host allocated"
        );
        if result != AAX_SUCCESS {
            return Err(result);
        }
        assert!(
            chunk.header().fSize as usize <= capacity,
            "GetChunk reports more data than the host allocated"
        );
        Ok(chunk.data().to_vec())
    }

    /// The plug-in's state as Pro Tools saves it: the chunk's size, then the chunk.
    pub(crate) fn save_chunk(&self) -> (AAX_CTypeID, Vec<u8>) {
        let size = self.chunk_size().expect("GetChunkSize");
        let data = self.get_chunk(size).expect("GetChunk");
        assert_eq!(data.len(), size, "GetChunk wrote GetChunkSize's size");
        (self.chunk_id(), data)
    }

    pub(crate) fn load_chunk(&mut self, id: AAX_CTypeID, data: &[u8]) -> AAX_Result {
        let mut chunk = Chunk::holding(id, data);
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().SetChunk)(self.model, id, chunk.as_mut_ptr()) }
    }

    pub(crate) fn compare_chunk(&self, id: AAX_CTypeID, data: &[u8]) -> bool {
        let mut chunk = Chunk::holding(id, data);
        let mut equal = 0;
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().CompareActiveChunk)(self.model, chunk.as_mut_ptr(), &mut equal) };
        equal != 0
    }

    /// The channel counts of the component's stems (main input, main output, aux).
    pub(crate) fn stem_channels(&self) -> (usize, usize, usize) {
        let channels = |property| {
            (self.component.properties.get(property).unwrap_or(0) as u32 & 0xFFFF) as usize
        };
        let aux: usize = self
            .component
            .aux_outputs
            .iter()
            .map(|(format, _)| (*format as u32 & 0xFFFF) as usize)
            .sum();
        (
            channels(AAX_eProperty_InputStemFormat),
            channels(AAX_eProperty_OutputStemFormat),
            aux,
        )
    }

    /// One block through the algorithm. `inputs` are the main stem's channels;
    /// `sidechain` the side-chain's when one is connected. Returns the main and aux
    /// output channels.
    ///
    /// The output buffers start out holding [`STALE`], as a host's hold whatever was
    /// last in them, and the output array is followed by canary channels a plug-in has
    /// no business reaching: writing to one fails the test.
    pub(crate) fn process(
        &mut self,
        inputs: &[Vec<f32>],
        sidechain: Option<&[f32]>,
    ) -> Vec<Vec<f32>> {
        let frames = inputs.first().map_or(256, Vec::len);
        let (main_in, main_out, aux) = self.stem_channels();
        assert_eq!(inputs.len(), main_in, "the stem's input channels");
        let mut audio_in: Vec<*const f32> = inputs.iter().map(|channel| channel.as_ptr()).collect();
        self.sidechain_index = match sidechain {
            Some(channel) => {
                audio_in.push(channel.as_ptr());
                (audio_in.len() - 1) as i32
            }
            None => 0,
        };
        let mut outputs = vec![vec![STALE; frames]; main_out + aux];
        let mut canaries = vec![vec![CANARY; frames]; CANARY_CHANNELS];
        let audio_out: Vec<*mut f32> = outputs
            .iter_mut()
            .chain(canaries.iter_mut())
            .map(|channel| channel.as_mut_ptr())
            .collect();
        self.buffer_length = frames as i32;
        let meters = self.meters.as_mut_ptr();
        let meters_slot = &meters as *const *mut f32;
        for (index, field) in self.component.fields.clone() {
            let slot = &mut self.slots[index as usize];
            match field {
                Field::AudioIn => *slot = audio_in.as_ptr() as usize,
                Field::AudioOut => *slot = audio_out.as_ptr() as usize,
                Field::BufferLength => *slot = &self.buffer_length as *const i32 as usize,
                Field::SideChain => *slot = &self.sidechain_index as *const i32 as usize,
                Field::Meters { .. } => *slot = meters_slot as usize,
                Field::MidiNode { .. } => *slot = 0,
                // Private data keeps the block `build_context` gave it.
                Field::Private { .. } => {}
                // A buffered port: the latest packet due by this block, if any.
                Field::DataIn { size } => {
                    let state = self.state.lock();
                    if let Some(payload) = state.delivered(index) {
                        let block = *slot as *mut u8;
                        let length = payload.len().min(size as usize);
                        // SAFETY: the slot points at this field's block, at least `size`
                        // bytes long (`build_context`).
                        unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), block, length) };
                    }
                }
            }
        }
        let context = self.slots.as_ptr() as *mut c_void;
        let contexts = [context];
        let process = self.component.process.expect("a process procedure");
        // SAFETY: the host's side of the contract: one context, each field filled as
        // the component described it, every buffer `frames` long and alive until the
        // call returns.
        unsafe { process(contexts.as_ptr(), contexts.as_ptr().add(1).cast::<c_void>()) };
        self.state.lock().blocks += 1;
        assert!(
            canaries.iter().flatten().all(|&sample| sample == CANARY),
            "the plug-in wrote past the output channels the host gave it"
        );
        outputs
    }

    pub(crate) fn meters(&self) -> &[f32] {
        &self.meters
    }

    /// The GUI, created through its create procedure and initialised with this
    /// instance's controller.
    pub(crate) fn create_gui(&self) -> Option<Gui> {
        let create = self.effect.proc(kAAX_ProcPtrID_Create_EffectGUI)?;
        // SAFETY: the plug-in registered this pointer as a create procedure, which has
        // this signature.
        let create: CreateProc = unsafe { std::mem::transmute(create) };
        // SAFETY: the host's side of the contract.
        let unknown = unsafe { create() };
        let mut gui: *mut c_void = std::ptr::null_mut();
        // SAFETY: the host's side of the contract.
        unsafe { objects::query_interface_any(unknown, &IID_IAAXEffectGUIV2, &mut gui) };
        release_any(unknown);
        assert!(!gui.is_null(), "the GUI answers V2");
        let gui = Gui(gui);
        // SAFETY: the host's side of the contract.
        let result = unsafe { (gui.vtbl().Initialize)(gui.0, self.controller.cast()) };
        assert_eq!(result, AAX_SUCCESS, "GUI Initialize");
        Some(gui)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().Uninitialize)(self.model) };
        release_any(self.model);
        release_any(self.controller);
    }
}

pub(crate) struct Gui(*mut c_void);

impl Gui {
    pub(crate) fn vtbl(&self) -> &'static AAX_IACFEffectGUI_V2Vtbl {
        // SAFETY: the pointer came from `QueryInterface` for the V2 GUI interface, so it
        // points at a pointer to that vtable, which is static.
        unsafe { &**self.0.cast::<*const AAX_IACFEffectGUI_V2Vtbl>() }
    }

    pub(crate) fn view_size(&self) -> Option<(f32, f32)> {
        let mut point = AAX_Point {
            vert: 0.0,
            horz: 0.0,
        };
        // SAFETY: the host's side of the contract.
        (unsafe { (self.vtbl().GetViewSize)(self.0, &mut point) } == AAX_SUCCESS)
            .then_some((point.horz, point.vert))
    }

    pub(crate) fn minimum_view_size(&self) -> Option<(f32, f32)> {
        let mut point = AAX_Point {
            vert: 0.0,
            horz: 0.0,
        };
        // SAFETY: the host's side of the contract.
        (unsafe { (self.vtbl().GetMinimumViewSize)(self.0, &mut point) } == AAX_SUCCESS)
            .then_some((point.horz, point.vert))
    }

    /// `UpdateScalingFactor`, through the SDK's scale-factor GUI interface (SDK 2.10).
    #[cfg(nova_aax_gui_scaling)]
    pub(crate) fn update_scaling_factor(&self, scale: f32) -> AAX_Result {
        let mut scaling: *mut c_void = std::ptr::null_mut();
        // SAFETY: the host's side of the contract.
        unsafe { objects::query_interface_any(self.0, &NOVA_SCALING_GUI_IID, &mut scaling) };
        assert!(
            !scaling.is_null(),
            "the GUI answers the scale-factor interface"
        );
        // SAFETY: the pointer came from `QueryInterface` for that interface, so it points
        // at a pointer to its static vtable.
        let vtbl = unsafe { &**scaling.cast::<*const NovaScalingGuiVtbl>() };
        // SAFETY: the host's side of the contract.
        let result = unsafe { (vtbl.UpdateScalingFactor)(scaling, std::ptr::null_mut(), scale) };
        release_any(scaling);
        result
    }

    pub(crate) fn detach(&self) -> AAX_Result {
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().SetViewContainer)(self.0, std::ptr::null_mut()) }
    }
}

impl Drop for Gui {
    fn drop(&mut self) {
        // SAFETY: the host's side of the contract.
        unsafe { (self.vtbl().Uninitialize)(self.0) };
        release_any(self.0);
    }
}
