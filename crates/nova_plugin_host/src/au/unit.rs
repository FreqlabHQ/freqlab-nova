//! The AudioUnit an instance and its processor share: its property listeners, what a
//! processor leaves for the main thread to undo, and its disposal.

use super::*;

/// Properties whose changes the host listens for, and the flag each sets. A unit says its
/// state changed (in its own editor, say) by notifying `ClassInfo`.
pub(super) const LISTENED: [(u32, u32); 7] = [
    (kAudioUnitProperty_ClassInfo, changed::STATE),
    (kAudioUnitProperty_Latency, changed::LATENCY),
    (kAudioUnitProperty_TailTime, changed::TAIL),
    (kAudioUnitProperty_ParameterList, changed::PARAMETERS),
    (kAudioUnitProperty_ParameterInfo, changed::PARAMETERS),
    (kAudioUnitProperty_PresentPreset, changed::PRESET),
    (kAudioUnitProperty_StreamFormat, changed::FORMAT),
];

pub(super) mod changed {
    pub(in crate::au) const LATENCY: u32 = 1;
    pub(in crate::au) const TAIL: u32 = 2;
    pub(in crate::au) const PARAMETERS: u32 = 4;
    pub(in crate::au) const PRESET: u32 = 8;
    pub(in crate::au) const FORMAT: u32 = 16;
    pub(in crate::au) const STATE: u32 = 32;
}

/// A property listener: records which properties changed (any thread), for `poll`.
pub(super) unsafe extern "C" fn property_changed(
    refcon: *mut c_void,
    _unit: AudioUnit,
    id: u32,
    _scope: u32,
    _element: u32,
) {
    // SAFETY: the refcon is the unit's boxed flags, alive until the listeners are removed.
    if let Some(flags) = unsafe { (refcon as *const std::sync::atomic::AtomicU32).as_ref() }
        && let Some((_, bit)) = LISTENED.iter().find(|(property, _)| *property == id)
    {
        flags.fetch_or(*bit, Ordering::AcqRel);
    }
}

/// The AudioUnit, shared by an instance and its processor; disposed with the last.
pub(crate) struct Unit {
    pub(crate) unit: AudioUnit,
    pub(crate) initialized: AtomicBool,
    /// What the processor caught the unit doing, for the instance to report.
    pub(crate) faults: FaultState,
    pub(super) main_thread: MainThread,
    /// What a processor dropped off the main thread left to undo there
    /// ([`settle`](Self::settle)).
    pub(super) released: Mutex<Option<processor::Released>>,
    /// Property changes since the last poll (`changed::*`), set by the listener.
    pub(super) changes: Box<std::sync::atomic::AtomicU32>,
    /// The parameter event listener (none if AudioToolbox couldn't make one) and what it
    /// queued since the last poll. The listener goes first.
    pub(super) listener: Option<Listener>,
    pub(super) param_events: Box<ParamEvents>,
    /// The `AVAudioUnit` that owns the AudioUnit when it was created through AVFoundation
    /// (it disposes the unit when released), else none: the host disposes it.
    pub(super) owner: Option<v3::ObjcObject>,
}

// SAFETY: AudioUnit calls are made from the instance's thread (properties) and the
// processor's thread (render, parameters), as AU hosts do; Audio Units are built for it.
unsafe impl Send for Unit {}
// SAFETY: as above.
unsafe impl Sync for Unit {}

impl Unit {
    /// A processor is going: its callbacks are taken out of the unit now on the main
    /// thread, else at the instance's next use (the state they point at is kept until
    /// then).
    pub(super) fn release_processor(&self, released: processor::Released) {
        if self.main_thread.is_current() {
            released.undo(self);
        } else {
            *self
                .released
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(released);
        }
    }

    /// Main thread: uninitialises a unit whose processor was dropped on another thread.
    pub(super) fn settle(&self) {
        let released = self
            .released
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        if let Some(released) = released {
            released.undo(self);
        }
    }

    pub(super) fn uninitialize(&self) {
        if self.initialized.swap(false, Ordering::AcqRel) {
            // SAFETY: initialized and not rendering (the processor is gone or idle).
            unsafe { AudioUnitUninitialize(self.unit) };
        }
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        // No parameter callbacks after this.
        self.listener = None;
        if !self.main_thread.is_current() {
            // The instance went first and the processor was dropped elsewhere: nothing is
            // left on the main thread to hand the unit to.
            log::warn!(
                target: "nova_plugin_host::threads",
                "an Audio Unit is uninitialised and disposed off the main thread: drop its \
                 processor before its instance, or on the main thread"
            );
        }
        self.settle();
        self.uninitialize();
        let refcon = &*self.changes as *const std::sync::atomic::AtomicU32 as *mut c_void;
        for (property, _) in LISTENED {
            // SAFETY: listeners added with this refcon; removed before disposal.
            unsafe {
                AudioUnitRemovePropertyListenerWithUserData(
                    self.unit,
                    property,
                    property_changed,
                    refcon,
                )
            };
        }
        if self.owner.take().is_none() {
            // SAFETY: the last user; disposal is the final call.
            unsafe { AudioComponentInstanceDispose(self.unit) };
        }
    }
}

/// A type an Audio Unit property is read into: plain data for which every bit pattern,
/// all zeroes included, is a value (integers, floats, raw pointers, and `repr(C)`
/// structs of those).
///
/// # Safety
///
/// Implementors are such types: [`get`] makes one from whatever bytes a unit wrote.
pub(super) unsafe trait PropertyValue: Copy {}

macro_rules! property_values {
    ($($type:ty),* $(,)?) => {
        // SAFETY: integers, floats, raw pointers and `repr(C)` structs of them.
        $(unsafe impl PropertyValue for $type {})*
    };
}

property_values!(i32, u32, f32, f64, AudioStreamBasicDescription, AUPreset);

// SAFETY: a raw pointer is valid as any bits (reading through it is the caller's matter).
unsafe impl<T> PropertyValue for *const T {}
// SAFETY: as for `*const T`.
unsafe impl<T> PropertyValue for *mut T {}

/// The property `id` of `unit` (a live unit, as every one in this module is), when the
/// unit has it.
pub(super) fn get<T: PropertyValue>(
    unit: AudioUnit,
    id: u32,
    scope: u32,
    element: u32,
) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    let mut size = size_of::<T>() as u32;
    // SAFETY: `size` bytes of storage for the property.
    let status = unsafe {
        AudioUnitGetProperty(
            unit,
            id,
            scope,
            element,
            value.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    // SAFETY: zeroed, then written by the unit, and any bytes are a `PropertyValue`.
    (status == 0).then(|| unsafe { value.assume_init() })
}

/// Sets the property `id` of `unit` (a live unit) to `value`, which must be of the
/// property's own type: the unit reads it as that.
pub(super) fn set<T>(unit: AudioUnit, id: u32, scope: u32, element: u32, value: &T) -> OSStatus {
    // SAFETY: a pointer to a live value of the property's type.
    unsafe {
        AudioUnitSetProperty(
            unit,
            id,
            scope,
            element,
            value as *const T as *const c_void,
            size_of::<T>() as u32,
        )
    }
}

pub(super) fn status(call: &'static str, status: OSStatus) -> Result<(), HostError> {
    if status == 0 {
        Ok(())
    } else {
        let error = HostError::Status { call, status };
        log::debug!(target: "nova_plugin_host::au", "{error}");
        Err(error)
    }
}
