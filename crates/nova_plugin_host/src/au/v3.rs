//! Version 3 Audio Units (app extensions).
//!
//! A v3 unit is created asynchronously (`AudioComponentInstantiate`, which v3 units
//! require), then driven through the v2 AudioUnit that AudioToolbox bridges it to, so
//! rendering, parameters, `ClassInfo` state, factory presets, MIDI and property listeners
//! take the v2 paths.
//!
//! Created through `AVAudioUnit` instead ([`AuInstantiateOptions::av_audio_unit`]), the
//! same instance is also reachable as its `AUAudioUnit`, which has what the bridge can't
//! show: the whole parameter tree (64-bit addresses), document state and user presets.

use std::ffi::CStr;
use std::sync::{Condvar, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::encode::{Encode, Encoding};
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSString;

use super::*;

/// A retained Objective-C object that may cross threads: AudioToolbox and AVFoundation
/// objects the host holds and messages from its own threads, as AU hosts do.
pub(crate) struct ObjcObject(pub(crate) Retained<AnyObject>);

// SAFETY: the objects held (AVAudioUnit, AUAudioUnit, view controllers) are only messaged
// from the instance's thread; moving the reference between threads is a pointer move.
unsafe impl Send for ObjcObject {}
// SAFETY: as above; shared references don't message them.
unsafe impl Sync for ObjcObject {}

// SAFETY: the C struct's layout (five UInt32s), named as the Objective-C runtime names it.
unsafe impl Encode for AudioComponentDescription {
    const ENCODING: Encoding = Encoding::Struct(
        "AudioComponentDescription",
        &[
            u32::ENCODING,
            u32::ENCODING,
            u32::ENCODING,
            u32::ENCODING,
            u32::ENCODING,
        ],
    );
}

/// Where a v3 unit runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuLoading {
    /// In its app extension's process (`kAudioComponentInstantiation_LoadOutOfProcess`):
    /// the usual way, and the only choice for units without
    /// [`can_load_in_process`](AuComponentInfo::can_load_in_process). A crash in the unit
    /// doesn't take the host down; every render is a round trip to the extension.
    #[default]
    OutOfProcess,
    /// In the host's process (`kAudioComponentInstantiation_LoadInProcess`), for units
    /// that allow it; AudioToolbox loads others out of process anyway.
    InProcess,
}

/// Which Audio Unit API a component found by its codes must implement. A plugin may ship
/// an AU v2 component and an AUv3 extension with the same codes, so sessions move between
/// them (Nova plugins do). macOS's registry then lists one component for the codes, and
/// with both installed it is the extension's. An AU v2 is reached for sure only through
/// its bundle ([`AuInstance::from_bundle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuApi {
    /// Whatever the registry lists for the codes.
    #[default]
    Any,
    /// A version 2 component (a `.component` bundle's factory function).
    V2,
    /// A version 3 unit (an app extension).
    V3,
}

impl AuApi {
    pub(crate) fn accepts(self, info: &AuComponentInfo) -> bool {
        match self {
            Self::Any => true,
            Self::V2 => !info.is_v3(),
            Self::V3 => info.is_v3(),
        }
    }
}

/// How [`AuInstance::instantiate`] creates a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuInstantiateOptions {
    /// Which process a v3 unit runs in ([`AuLoading::OutOfProcess`] by default).
    pub loading: AuLoading,
    /// How long to wait for the unit (an extension's process may have to start). The
    /// creation is abandoned after it; a unit arriving later is disposed of.
    pub timeout: Duration,
    /// Create it through `AVAudioUnit` rather than `AudioComponentInstantiate`, which keeps
    /// the unit's `AUAudioUnit` too (the [`v3_params`](AuInstance::v3_params),
    /// [`save_document_state`](AuInstance::save_document_state) and user-preset calls need
    /// it). The AudioUnit is the same bridged one either way.
    pub av_audio_unit: bool,
    /// The API the component found by its codes must implement; another is refused
    /// rather than hosted in its place.
    pub api: AuApi,
}

impl Default for AuInstantiateOptions {
    fn default() -> Self {
        Self {
            loading: AuLoading::OutOfProcess,
            timeout: Duration::from_secs(10),
            av_audio_unit: false,
            api: AuApi::Any,
        }
    }
}

/// A parameter of a v3 unit's `AUParameterTree`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuV3Param {
    /// The parameter's address; v3 addresses are 64-bit (the bridge shows the low 32 bits
    /// as the v2 parameter ID).
    pub address: u64,
    /// The parameter's identifier within its group.
    pub identifier: String,
    /// The tree path (`group.subgroup.identifier`).
    pub key_path: String,
    /// Display name.
    pub name: String,
    /// Lowest plain value.
    pub min: f32,
    /// Highest plain value.
    pub max: f32,
    /// Current plain value.
    pub value: f32,
    /// `AudioUnitParameterUnit`.
    pub unit: u32,
    /// `AudioUnitParameterOptions` (the v2 `kAudioUnitParameterFlag_*` bits).
    pub flags: u32,
    /// Names for each value of an indexed parameter.
    pub value_strings: Vec<String>,
}

/// A user preset of a v3 unit (`AUAudioUnitPreset`; user presets have negative numbers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuUserPreset {
    /// The preset's number (negative for a user preset).
    pub number: i64,
    /// Display name.
    pub name: String,
}

/// What an asynchronous completion hands back, and whether anyone still waits for it.
enum Slot<T> {
    Waiting,
    Done(T),
    /// The waiter gave up (or already took its result).
    Closed,
}

/// A one-shot completion that a thread waits for with a timeout. AudioToolbox may deliver
/// v3 completions through the main queue, so a waiter on the main thread runs the main
/// run loop rather than blocking it. A waiter on another thread blocks; if the main thread
/// is itself blocked waiting for that thread, the completion can't come and the wait
/// times out instead of deadlocking.
pub(crate) struct Completion<T>(Arc<(Mutex<Slot<T>>, Condvar)>);

impl<T> Clone for Completion<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Completion<T> {
    pub(crate) fn new() -> Self {
        Self(Arc::new((Mutex::new(Slot::Waiting), Condvar::new())))
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot<T>> {
        self.0.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Hands `value` to the waiter. Returns it when nobody waits any more (timed out, or a
    /// second call), for the caller to dispose of.
    pub(crate) fn complete(&self, value: T) -> Option<T> {
        let mut slot = self.slot();
        match *slot {
            Slot::Waiting => {
                *slot = Slot::Done(value);
                self.0.1.notify_all();
                None
            }
            _ => Some(value),
        }
    }

    /// Waits up to `timeout`; `None` if nothing came (the completion is then closed).
    pub(crate) fn wait(&self, timeout: Duration) -> Option<T> {
        let deadline = Instant::now() + timeout;
        // SAFETY: no preconditions.
        let on_main = unsafe { pthread_main_np() } != 0;
        let mut slot = self.slot();
        loop {
            if matches!(*slot, Slot::Done(_)) {
                return match std::mem::replace(&mut *slot, Slot::Closed) {
                    Slot::Done(value) => Some(value),
                    _ => None,
                };
            }
            let now = Instant::now();
            if now >= deadline {
                *slot = Slot::Closed;
                return None;
            }
            let left = deadline - now;
            if on_main {
                drop(slot);
                let step = left.min(Duration::from_millis(10)).as_secs_f64();
                // SAFETY: the main thread's own run loop, run briefly in the default mode
                // (which services the main dispatch queue).
                let result = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
                // kCFRunLoopRunFinished: nothing to run yet, so it returned at once.
                if result == 1 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                slot = self.slot();
            } else {
                slot = self
                    .0
                    .1
                    .wait_timeout(slot, left)
                    .unwrap_or_else(|poison| poison.into_inner())
                    .0;
            }
        }
    }
}

/// An AudioUnit handed over by `AudioComponentInstantiate`.
struct CreatedUnit(AudioUnit);

// SAFETY: a fresh instance nobody else uses yet; only the pointer moves.
unsafe impl Send for CreatedUnit {}

/// Loads AVFAudio (where `AVAudioUnit` lives) once, so the class can be looked up without
/// linking the framework into every program that uses this crate.
fn av_audio_unit_class() -> Option<&'static AnyClass> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    let loaded = *LOADED.get_or_init(|| {
        const PATH: &CStr = c"/System/Library/Frameworks/AVFAudio.framework/AVFAudio";
        // SAFETY: a system framework, loaded lazily and never unloaded.
        !unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY) }.is_null()
    });
    loaded.then(|| AnyClass::get(c"AVAudioUnit")).flatten()
}

/// An NSString's text.
fn text(string: Option<Retained<NSString>>) -> String {
    string.map(|s| s.to_string()).unwrap_or_default()
}

/// An `NSError`'s description, for messages.
fn error_text(error: *mut AnyObject) -> String {
    // SAFETY: a live NSError (or null) handed to the host.
    let Some(error) = (unsafe { error.as_ref() }) else {
        return "unknown error".into();
    };
    // SAFETY: NSError answers both.
    let (code, description): (isize, Option<Retained<NSString>>) = unsafe {
        (
            msg_send![error, code],
            msg_send![error, localizedDescription],
        )
    };
    format!("{} (code {code})", text(description))
}

/// The objects of an NSArray.
fn array_items(array: &AnyObject) -> Vec<Retained<AnyObject>> {
    // SAFETY: an NSArray of objects.
    unsafe {
        let count: usize = msg_send![array, count];
        (0..count)
            .map(|index| msg_send![array, objectAtIndex: index])
            .collect()
    }
}

impl AuInstance {
    /// Creates a component asynchronously, waiting up to `options.timeout` for it:
    /// `AudioComponentInstantiate` (or `AVAudioUnit`), which works for every unit and is
    /// required for v3 ones. [`new`](Self::new) already takes this path for v3 units, with
    /// the default options. On the main thread the wait runs the main run loop (the
    /// completion may come through it); elsewhere, the main thread must not be blocked
    /// waiting for the caller.
    ///
    /// # Errors
    ///
    /// - [`HostError::UnknownPlugin`] if no component has these codes, or the one found
    ///   implements another API than `options.api`.
    /// - [`HostError::CreateFailed`] if the component can't be created.
    /// - [`HostError::TimedOut`] if it isn't created within `options.timeout`.
    /// - [`HostError::Unsupported`] if `AVAudioUnit` is asked for and unavailable.
    pub fn instantiate(
        description: AuDescription,
        options: AuInstantiateOptions,
    ) -> Result<Self, HostError> {
        let component = registered_component(&description)
            .or_else(|| {
                let raw = description.raw();
                // SAFETY: a valid description.
                let found = unsafe { AudioComponentFindNext(ptr::null_mut(), &raw) };
                (!found.is_null()).then_some(found)
            })
            .ok_or_else(|| HostError::UnknownPlugin(description.id()))?;
        let info = component_info(component).ok_or(HostError::CreateFailed(description.id()))?;
        if !options.api.accepts(&info) {
            return Err(api_mismatch(&description, options.api));
        }
        Self::instantiate_component(component, info, options)
    }

    pub(super) fn instantiate_component(
        component: AudioComponent,
        info: AuComponentInfo,
        options: AuInstantiateOptions,
    ) -> Result<Self, HostError> {
        let loading = match options.loading {
            AuLoading::OutOfProcess => kAudioComponentInstantiation_LoadOutOfProcess,
            AuLoading::InProcess => kAudioComponentInstantiation_LoadInProcess,
        };
        if options.av_audio_unit {
            return Self::instantiate_av(info, loading, options.timeout);
        }
        let id = info.description.id();
        let completion = Completion::<(CreatedUnit, OSStatus)>::new();
        let handler = completion.clone();
        let block = RcBlock::new(move |unit: AudioUnit, code: OSStatus| {
            if let Some((CreatedUnit(late), _)) = handler.complete((CreatedUnit(unit), code))
                && !late.is_null()
            {
                // SAFETY: an instance nobody took (the host stopped waiting); disposing of
                // it is its only use.
                unsafe { AudioComponentInstanceDispose(late) };
            }
        });
        // SAFETY: a registered component; AudioToolbox copies the block.
        unsafe { AudioComponentInstantiate(component, loading, &*block) };
        let (CreatedUnit(unit), code) =
            completion
                .wait(options.timeout)
                .ok_or_else(|| HostError::TimedOut {
                    call: format!("AudioComponentInstantiate ({id})"),
                    millis: crate::error::millis(options.timeout),
                })?;
        if code != 0 || unit.is_null() {
            if !unit.is_null() {
                // SAFETY: a unit the host won't use.
                unsafe { AudioComponentInstanceDispose(unit) };
            }
            return Err(HostError::CreateFailed(format!(
                "{id}: AudioComponentInstantiate failed with OSStatus {code}"
            )));
        }
        Ok(Self::wrap(info, unit, None, None))
    }

    fn instantiate_av(
        info: AuComponentInfo,
        loading: u32,
        timeout: Duration,
    ) -> Result<Self, HostError> {
        let id = info.description.id();
        let class = av_audio_unit_class().ok_or(HostError::Unsupported("AVAudioUnit"))?;
        let completion = Completion::<Result<ObjcObject, String>>::new();
        let handler = completion.clone();
        let block = RcBlock::new(move |unit: *mut AnyObject, error: *mut AnyObject| {
            // SAFETY: the AVAudioUnit handed to the handler (or null); retained to keep it.
            let result = match unsafe { Retained::retain(unit) } {
                Some(unit) => Ok(ObjcObject(unit)),
                None => Err(error_text(error)),
            };
            // A unit nobody waits for any more is released here, which disposes of it.
            drop(handler.complete(result));
        });
        let mut description = info.description.raw();
        description.componentFlags = info.flags;
        // SAFETY: AVAudioUnit's class method with its declared argument types; it copies
        // the block.
        let () = autoreleasepool(|_| unsafe {
            msg_send![
                class,
                instantiateWithComponentDescription: description,
                options: loading,
                completionHandler: &*block
            ]
        });
        let av = completion
            .wait(timeout)
            .ok_or_else(|| HostError::TimedOut {
                call: format!("AVAudioUnit instantiation ({id})"),
                millis: crate::error::millis(timeout),
            })?
            .map_err(|message| HostError::CreateFailed(format!("{id}: {message}")))?;
        // SAFETY: AVAudioUnit's documented properties: the AudioUnit it owns and its
        // AUAudioUnit.
        let (unit, au): (*mut c_void, Option<Retained<AnyObject>>) = autoreleasepool(|_| unsafe {
            (msg_send![&*av.0, audioUnit], msg_send![&*av.0, AUAudioUnit])
        });
        if unit.is_null() {
            return Err(HostError::CreateFailed(format!("{id}: no AudioUnit")));
        }
        Ok(Self::wrap(info, unit, Some(av), au.map(ObjcObject)))
    }

    /// The unit's `AUAudioUnit`, when it was created through `AVAudioUnit`
    /// ([`AuInstantiateOptions::av_audio_unit`]): for calls this crate doesn't wrap.
    pub fn au_audio_unit(&self) -> Option<&AnyObject> {
        self.au_audio_unit.as_ref().map(|object| &*object.0)
    }

    fn au(&self) -> Result<&AnyObject, HostError> {
        self.au_audio_unit().ok_or(HostError::Unsupported(
            "AUAudioUnit (instantiate through AVAudioUnit)",
        ))
    }

    /// Whether the unit runs in another process (`kAudioUnitProperty_LoadedOutOfProcess`);
    /// `None` when the unit doesn't say (v2 units).
    pub fn is_loaded_out_of_process(&self) -> Option<bool> {
        get::<u32>(
            self.raw(),
            kAudioUnitProperty_LoadedOutOfProcess,
            kAudioUnitScope_Global,
            0,
        )
        .map(|value| value != 0)
    }

    /// Every parameter of the unit's `AUParameterTree`, with full 64-bit addresses.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit` (see
    /// [`AuInstantiateOptions::av_audio_unit`]).
    pub fn v3_params(&self) -> Result<Vec<AuV3Param>, HostError> {
        let au = self.au()?;
        Ok(autoreleasepool(|_| {
            self.tree_params(au)
                .iter()
                .map(|parameter| {
                    // SAFETY: AUParameter's documented properties and their types.
                    unsafe {
                        let strings: Option<Retained<AnyObject>> =
                            msg_send![&**parameter, valueStrings];
                        AuV3Param {
                            address: msg_send![&**parameter, address],
                            identifier: text(msg_send![&**parameter, identifier]),
                            key_path: text(msg_send![&**parameter, keyPath]),
                            name: text(msg_send![&**parameter, displayName]),
                            min: msg_send![&**parameter, minValue],
                            max: msg_send![&**parameter, maxValue],
                            value: msg_send![&**parameter, value],
                            unit: msg_send![&**parameter, unit],
                            flags: msg_send![&**parameter, flags],
                            value_strings: strings
                                .map(|strings| {
                                    array_items(&strings)
                                        .into_iter()
                                        .map(|item| {
                                            // SAFETY: valueStrings holds NSStrings.
                                            text(Some(Retained::cast_unchecked::<NSString>(item)))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        }
                    }
                })
                .collect()
        }))
    }

    fn tree_params(&self, au: &AnyObject) -> Vec<Retained<AnyObject>> {
        // SAFETY: AUAudioUnit's parameterTree and AUParameterTree's allParameters.
        unsafe {
            let tree: Option<Retained<AnyObject>> = msg_send![au, parameterTree];
            let Some(tree) = tree else {
                return Vec::new();
            };
            let all: Option<Retained<AnyObject>> = msg_send![&*tree, allParameters];
            all.map(|all| array_items(&all)).unwrap_or_default()
        }
    }

    fn tree_param(&self, address: u64) -> Result<Retained<AnyObject>, HostError> {
        let au = self.au()?;
        self.tree_params(au)
            .into_iter()
            .find(|parameter| {
                // SAFETY: AUParameter's address property.
                let found: u64 = unsafe { msg_send![&**parameter, address] };
                found == address
            })
            .ok_or_else(|| HostError::InvalidArgument(format!("no parameter at {address}")))
    }

    /// A tree parameter's value, by its 64-bit address.
    pub fn v3_param_value(&self, address: u64) -> Option<f32> {
        autoreleasepool(|_| {
            let parameter = self.tree_param(address).ok()?;
            // SAFETY: AUParameter's value property.
            Some(unsafe { msg_send![&*parameter, value] })
        })
    }

    /// Sets a tree parameter by its 64-bit address (`AUParameter.value`, which tells the
    /// unit and its observers, this host's listener included).
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a non-finite value or an address the tree
    /// doesn't have; [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit`.
    pub fn set_v3_param(&mut self, address: u64, value: f32) -> Result<(), HostError> {
        if !value.is_finite() {
            return Err(HostError::InvalidArgument(format!("{value} for {address}")));
        }
        autoreleasepool(|_| {
            let parameter = self.tree_param(address)?;
            // SAFETY: AUParameter's value setter.
            let () = unsafe { msg_send![&*parameter, setValue: value] };
            Ok(())
        })
    }

    /// The unit's state for a document (`AUAudioUnit.fullStateForDocument`, which may hold
    /// more than [`save_state`](Self::save_state)'s `ClassInfo`), as a binary property list.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit`;
    /// [`HostError::Refused`] if the unit gives no state; [`HostError::State`] if it can't
    /// be serialised.
    pub fn save_document_state(&self) -> Result<Vec<u8>, HostError> {
        let au = self.au()?;
        autoreleasepool(|_| {
            // SAFETY: AUAudioUnit's fullStateForDocument, an NSDictionary (or nil).
            let state: Option<Retained<AnyObject>> = unsafe { msg_send![au, fullStateForDocument] };
            let state = state.ok_or(HostError::Refused("fullStateForDocument"))?;
            // SAFETY: the dictionary just returned, alive for the call.
            unsafe { plist_bytes(Retained::as_ptr(&state) as CFTypeRef) }
        })
    }

    /// Restores state from [`save_document_state`](Self::save_document_state)
    /// (`AUAudioUnit.fullStateForDocument`).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit`;
    /// [`HostError::State`] if the bytes aren't a property-list dictionary.
    pub fn load_document_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        let au = self.au()?;
        let list = plist_from_bytes(bytes)?;
        // SAFETY: a property list is an NSDictionary or another plist object, toll-free
        // bridged; AUAudioUnit takes a dictionary (checked) and copies what it keeps.
        let result = autoreleasepool(|_| unsafe {
            let object = &*(list as *const AnyObject);
            let dictionary = AnyClass::get(c"NSDictionary")
                .is_some_and(|class| msg_send![object, isKindOfClass: class]);
            if !dictionary {
                return Err(HostError::State("not a dictionary".into()));
            }
            let () = msg_send![au, setFullStateForDocument: object];
            Ok(())
        });
        // SAFETY: created by plist_from_bytes.
        unsafe { CFRelease(list) };
        result
    }

    /// Whether the unit keeps user presets (`AUAudioUnit.supportsUserPresets`).
    pub fn supports_user_presets(&self) -> bool {
        let Ok(au) = self.au() else { return false };
        // SAFETY: a BOOL property (macOS 10.15+, checked).
        unsafe {
            let known: bool = msg_send![au, respondsToSelector: objc2::sel!(supportsUserPresets)];
            known && msg_send![au, supportsUserPresets]
        }
    }

    fn user_preset_objects(&self) -> Result<Vec<Retained<AnyObject>>, HostError> {
        let au = self.au()?;
        if !self.supports_user_presets() {
            return Err(HostError::Unsupported("user presets"));
        }
        // SAFETY: an NSArray of AUAudioUnitPreset.
        let presets: Option<Retained<AnyObject>> = unsafe { msg_send![au, userPresets] };
        Ok(presets
            .map(|presets| array_items(&presets))
            .unwrap_or_default())
    }

    /// The unit's user presets (`AUAudioUnit.userPresets`).
    pub fn user_presets(&self) -> Vec<AuUserPreset> {
        autoreleasepool(|_| {
            self.user_preset_objects()
                .unwrap_or_default()
                .iter()
                .map(|preset| preset_info(preset))
                .collect()
        })
    }

    /// Saves the unit's current state as a user preset named `name`
    /// (`saveUserPreset:error:`), replacing one of that name; returns its number.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit` or
    /// it keeps no user presets; [`HostError::Refused`] if the save fails.
    pub fn save_user_preset(&mut self, name: &str) -> Result<i64, HostError> {
        let au = self.au()?;
        autoreleasepool(|_| {
            let existing: Vec<AuUserPreset> = self
                .user_preset_objects()?
                .iter()
                .map(|preset| preset_info(preset))
                .collect();
            // User presets are numbered below zero (factory presets from zero up).
            let number = existing
                .iter()
                .find(|preset| preset.name == name)
                .map(|preset| preset.number)
                .unwrap_or_else(|| existing.iter().map(|p| p.number).min().unwrap_or(0).min(0) - 1);
            let preset = new_preset(number, name)?;
            let mut error: *mut AnyObject = ptr::null_mut();
            // SAFETY: AUAudioUnit's saveUserPreset:error: with a preset and an error slot.
            let saved: bool = unsafe { msg_send![au, saveUserPreset: &*preset, error: &mut error] };
            if saved {
                Ok(number)
            } else {
                log::debug!(
                    target: "nova_plugin_host::au",
                    "saveUserPreset: {}",
                    error_text(error)
                );
                Err(HostError::Refused("saveUserPreset:error:"))
            }
        })
    }

    /// Loads a user preset by number (`AUAudioUnit.currentPreset`).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit` or
    /// it keeps no user presets; [`HostError::InvalidArgument`] if it has no such preset.
    pub fn load_user_preset(&mut self, number: i64) -> Result<(), HostError> {
        let au = self.au()?;
        autoreleasepool(|_| {
            let preset = self.user_preset(number)?;
            // SAFETY: AUAudioUnit's currentPreset setter with one of its user presets.
            let () = unsafe { msg_send![au, setCurrentPreset: &*preset] };
            Ok(())
        })
    }

    /// Deletes a user preset by number (`deleteUserPreset:error:`).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the unit wasn't created through `AVAudioUnit` or
    /// it keeps no user presets; [`HostError::InvalidArgument`] if it has no such preset;
    /// [`HostError::Refused`] if the deletion fails.
    pub fn delete_user_preset(&mut self, number: i64) -> Result<(), HostError> {
        let au = self.au()?;
        autoreleasepool(|_| {
            let preset = self.user_preset(number)?;
            let mut error: *mut AnyObject = ptr::null_mut();
            // SAFETY: AUAudioUnit's deleteUserPreset:error: with one of its user presets.
            let deleted: bool =
                unsafe { msg_send![au, deleteUserPreset: &*preset, error: &mut error] };
            if deleted {
                Ok(())
            } else {
                log::debug!(
                    target: "nova_plugin_host::au",
                    "deleteUserPreset: {}",
                    error_text(error)
                );
                Err(HostError::Refused("deleteUserPreset:error:"))
            }
        })
    }

    fn user_preset(&self, number: i64) -> Result<Retained<AnyObject>, HostError> {
        self.user_preset_objects()?
            .into_iter()
            .find(|preset| preset_info(preset).number == number)
            .ok_or_else(|| HostError::InvalidArgument(format!("no user preset {number}")))
    }
}

fn preset_info(preset: &AnyObject) -> AuUserPreset {
    // SAFETY: AUAudioUnitPreset's number and name.
    unsafe {
        let number: isize = msg_send![preset, number];
        AuUserPreset {
            number: number as i64,
            name: text(msg_send![preset, name]),
        }
    }
}

fn new_preset(number: i64, name: &str) -> Result<Retained<AnyObject>, HostError> {
    let class =
        AnyClass::get(c"AUAudioUnitPreset").ok_or(HostError::Unsupported("AUAudioUnitPreset"))?;
    let name = NSString::from_str(name);
    // SAFETY: AUAudioUnitPreset's `new` and its number and name setters.
    unsafe {
        let preset: Retained<AnyObject> = msg_send![class, new];
        let () = msg_send![&*preset, setNumber: number as isize];
        let () = msg_send![&*preset, setName: &*name];
        Ok(preset)
    }
}

/// A property list (CF or toll-free bridged Foundation object) as binary plist bytes.
///
/// # Safety
///
/// `list` is a live property list object.
pub(super) unsafe fn plist_bytes(list: CFTypeRef) -> Result<Vec<u8>, HostError> {
    // SAFETY: a live property list, as the caller promises; the data made from it is
    // copied out and released.
    unsafe {
        let data = CFPropertyListCreateData(
            ptr::null(),
            list,
            kCFPropertyListBinaryFormat_v1_0,
            0,
            ptr::null_mut(),
        );
        if data.is_null() {
            return Err(HostError::State("couldn't serialise the state".into()));
        }
        let bytes =
            std::slice::from_raw_parts(CFDataGetBytePtr(data), CFDataGetLength(data) as usize)
                .to_vec();
        CFRelease(data);
        Ok(bytes)
    }
}

/// Parses property-list bytes; the caller releases the result.
pub(super) fn plist_from_bytes(bytes: &[u8]) -> Result<CFTypeRef, HostError> {
    // SAFETY: the bytes outlive the data object, which is released.
    let list = unsafe {
        let data = CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex);
        if data.is_null() {
            return Err(HostError::State("out of memory".into()));
        }
        let list = CFPropertyListCreateWithData(
            ptr::null(),
            data,
            kCFPropertyListImmutable,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        CFRelease(data);
        list
    };
    if list.is_null() {
        return Err(HostError::State("not a property list".into()));
    }
    Ok(list)
}

/// The error for a component of the codes that implements the other API.
pub(super) fn api_mismatch(description: &AuDescription, api: AuApi) -> HostError {
    HostError::UnknownPlugin(match api {
        AuApi::V2 => format!(
            "{}: the registry lists an AUv3 extension for these codes; load the AU v2 by its bundle",
            description.id()
        ),
        _ => format!(
            "{}: no AUv3 extension is registered for these codes",
            description.id()
        ),
    })
}
