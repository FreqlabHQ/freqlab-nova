//! ACF's object model in Rust: Nova's objects (reference counted, answering
//! `QueryInterface` for each interface version they implement) and smart pointers to the
//! host's.
//!
//! IACFUnknown is COM's IUnknown. Every interface Nova implements is one versioned
//! hierarchy (`AAX_IACFEffectParameters` and its `_V2` to `_V4`, say), and the generated
//! vtable of the newest version starts with every older version's slots, so one vtable
//! pointer serves them all and `QueryInterface` returns the object itself.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::sys::{
    AAX_ERROR_NULL_ARGUMENT, AAX_ERROR_UNKNOWN_EXCEPTION, AAX_Result, AAX_SUCCESS,
    ACF_E_NOINTERFACE, ACF_E_POINTER, ACF_OK, ACFRESULT, IACFUnknownVtbl, IID_IACFUnknown, acfIID,
    acfUInt32,
};

/// Nova objects alive, for `ACFCanUnloadNow`.
static LIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);

pub(crate) fn live_objects() -> u32 {
    LIVE_OBJECTS.load(Ordering::Acquire)
}

pub(crate) fn same_iid(a: &acfIID, b: &acfIID) -> bool {
    a.Data1 == b.Data1 && a.Data2 == b.Data2 && a.Data3 == b.Data3 && a.Data4 == b.Data4
}

pub(crate) use nova_format_runtime::guard;

/// [`guard`] for methods returning an `AAX_Result`. `what` names the method in the log
/// ("aax GetChunk").
pub(crate) fn guard_result(what: &str, body: impl FnOnce() -> AAX_Result) -> AAX_Result {
    guard(what, AAX_ERROR_UNKNOWN_EXCEPTION, body)
}

/// A host interface as its generated vtable type, with the IID that asks a host object
/// for it, so a `QueryInterface` can't pair one interface's ID with another's vtable.
///
/// # Safety
///
/// `IID` must be the ID of the interface whose vtable layout the implementing type is.
pub(crate) unsafe trait Interface: 'static {
    const IID: acfIID;
}

/// Implements [`Interface`] for vtable types, each with its interface ID.
macro_rules! interfaces {
    ($($vtbl:ident => $iid:ident),* $(,)?) => {
        $(
            // SAFETY: the generator emits both from the same class declaration's header:
            // the ID is the one the SDK defines for the interface this vtable belongs to.
            unsafe impl Interface for crate::sys::$vtbl {
                const IID: acfIID = crate::sys::$iid;
            }
        )*
    };
}

interfaces! {
    IACFComponentFactoryVtbl => IID_IACFComponentFactory,
    IACFPluginDefinitionVtbl => IID_IACFPluginDefinition,
    AAX_IACFCollectionVtbl => IID_IAAXCollectionV1,
    AAX_IACFEffectDescriptorVtbl => IID_IAAXEffectDescriptorV1,
    AAX_IACFComponentDescriptorVtbl => IID_IAAXComponentDescriptorV1,
    AAX_IACFPropertyMapVtbl => IID_IAAXPropertyMapV1,
    AAX_IACFControllerVtbl => IID_IAAXControllerV1,
    AAX_IACFController_V2Vtbl => IID_IAAXControllerV2,
    AAX_IACFController_V3Vtbl => IID_IAAXControllerV3,
    AAX_IACFTransportVtbl => IID_IAAXTransportV1,
    AAX_IACFTransport_V2Vtbl => IID_IAAXTransportV2,
    AAX_IACFAutomationDelegateVtbl => IID_IAAXAutomationDelegateV1,
    AAX_IACFViewContainerVtbl => IID_IAAXViewContainerV1,
    AAX_IACFEffectParametersVtbl => IID_IAAXEffectParametersV1,
}

/// A class of Nova objects the host holds through ACF interfaces.
pub(crate) trait ComClass: Send + Sync + Sized + 'static {
    /// The vtable of the newest interface version the class implements.
    type Vtbl: 'static;

    fn vtbl() -> &'static Self::Vtbl;

    /// Whether `QueryInterface` for `iid` returns this object (IACFUnknown is answered
    /// for every class).
    fn implements(iid: &acfIID) -> bool;
}

/// A Nova object: its vtable pointer first, so the host's interface pointer is the
/// object's address.
#[repr(C)]
pub(crate) struct ComObject<T: ComClass> {
    vtbl: *const T::Vtbl,
    refs: AtomicU32,
    data: T,
}

impl<T: ComClass> ComObject<T> {
    /// A new object with one reference, owned by the caller (the host, once returned).
    pub(crate) fn create(data: T) -> *mut c_void {
        LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
        Box::into_raw(Box::new(Self {
            vtbl: T::vtbl(),
            refs: AtomicU32::new(1),
            data,
        }))
        .cast()
    }

    /// # Safety
    ///
    /// `this` is an interface pointer to a live `ComObject<T>` (one the host got from
    /// [`ComObject::create`] and hasn't released).
    pub(crate) unsafe fn data<'a>(this: *mut c_void) -> &'a T {
        // SAFETY: the caller guarantees a live ComObject<T> at `this`.
        unsafe { &(*this.cast::<Self>()).data }
    }

    /// The object's data if `unknown` is one of this class's objects (the host hands back
    /// the pointers it was given; its vtable identifies the class).
    ///
    /// # Safety
    ///
    /// `unknown` is null or a live ACF interface pointer.
    pub(crate) unsafe fn downcast<'a>(unknown: *mut c_void) -> Option<&'a T> {
        if unknown.is_null() {
            return None;
        }
        // SAFETY: every ACF interface pointer points at its vtable pointer.
        let vtbl = unsafe { *unknown.cast::<*const T::Vtbl>() };
        // SAFETY: the vtable says the object is a ComObject<T>.
        std::ptr::eq(vtbl, T::vtbl()).then(|| unsafe { Self::data(unknown) })
    }
}

/// `QueryInterface` for class `T`.
pub(crate) unsafe extern "system" fn query_interface<T: ComClass>(
    this: *mut c_void,
    iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    guard("aax QueryInterface", ACF_E_NOINTERFACE, || {
        if out.is_null() || iid.is_null() {
            return ACF_E_POINTER;
        }
        // SAFETY: the host passes a valid IID and out pointer.
        let iid = unsafe { &*iid };
        if same_iid(iid, &IID_IACFUnknown) || T::implements(iid) {
            // SAFETY: `this` is a live ComObject<T>; the reference returned is counted.
            unsafe {
                add_ref::<T>(this);
                *out = this;
            }
            ACF_OK
        } else {
            // SAFETY: `out` was checked for null and is the host's out pointer.
            unsafe { *out = std::ptr::null_mut() };
            ACF_E_NOINTERFACE
        }
    })
}

/// `AddRef` for class `T`. Unguarded: an atomic add can't panic.
pub(crate) unsafe extern "system" fn add_ref<T: ComClass>(this: *mut c_void) -> acfUInt32 {
    // SAFETY: the host calls through `T`'s vtable, which only `ComObject<T>`s carry, on an
    // object it holds a reference to.
    let object = unsafe { &*this.cast::<ComObject<T>>() };
    object.refs.fetch_add(1, Ordering::Relaxed) + 1
}

/// `Release` for class `T`.
pub(crate) unsafe extern "system" fn release<T: ComClass>(this: *mut c_void) -> acfUInt32 {
    guard("aax Release", 0, || {
        // SAFETY: as in `add_ref`: a live `ComObject<T>` the host holds a reference to.
        let object = unsafe { &*this.cast::<ComObject<T>>() };
        let remaining = object.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if remaining == 0 {
            // SAFETY: the last reference is gone; the object came from Box::into_raw.
            drop(unsafe { Box::from_raw(this.cast::<ComObject<T>>()) });
            LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
        }
        remaining
    })
}

/// A counted reference to one of the host's objects, through its interface `V` (the
/// generated vtable type). Released on drop.
pub(crate) struct HostPtr<V: Interface> {
    this: NonNull<c_void>,
    _vtbl: std::marker::PhantomData<&'static V>,
}

// SAFETY: ACF objects are reference counted with thread-safe counts, and every call Nova
// makes through one follows the host's threading rules for that interface.
unsafe impl<V: Interface> Send for HostPtr<V> {}
// SAFETY: as for `Send`: the type has no state of its own beyond the counted pointer.
unsafe impl<V: Interface> Sync for HostPtr<V> {}

impl<V: Interface> HostPtr<V> {
    /// Takes over a reference the host handed out (a create or `QueryInterface` result).
    ///
    /// # Safety
    ///
    /// `this` is null or a counted ACF interface pointer the host returned for `V::IID`.
    pub(crate) unsafe fn from_owned(this: *mut c_void) -> Option<Self> {
        NonNull::new(this).map(|this| Self {
            this,
            _vtbl: std::marker::PhantomData,
        })
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.this.as_ptr()
    }

    pub(crate) fn vtbl(&self) -> &'static V {
        // SAFETY: the pointer was returned for `V::IID` (the constructors' contract), so
        // it points at a pointer to a `V`. A host's vtables are static data of its
        // binary, which outlives every plug-in it loads.
        unsafe { &**self.this.as_ptr().cast::<*const V>() }
    }

    /// The object through interface `W`.
    pub(crate) fn query<W: Interface>(&self) -> Option<HostPtr<W>> {
        // SAFETY: the pointer is live while `self` holds its reference.
        unsafe { query(self.as_ptr()) }
    }
}

impl<V: Interface> Clone for HostPtr<V> {
    fn clone(&self) -> Self {
        // SAFETY: the pointer is a live ACF object while `self` holds its reference; its
        // first slots are IACFUnknown's.
        unsafe { (unknown_vtbl(self.as_ptr()).AddRef)(self.as_ptr()) };
        // The reference just added is the clone's.
        Self {
            this: self.this,
            _vtbl: std::marker::PhantomData,
        }
    }
}

impl<V: Interface> Drop for HostPtr<V> {
    fn drop(&mut self) {
        // SAFETY: this pointer's reference is released once, here.
        unsafe { (unknown_vtbl(self.as_ptr()).Release)(self.as_ptr()) };
    }
}

/// The IACFUnknown slots every ACF vtable starts with.
///
/// # Safety
///
/// `this` is a live ACF interface pointer.
unsafe fn unknown_vtbl(this: *mut c_void) -> &'static IACFUnknownVtbl {
    // SAFETY: every ACF vtable begins with QueryInterface, AddRef and Release.
    unsafe { &**this.cast::<*const IACFUnknownVtbl>() }
}

/// `QueryInterface` on any ACF pointer, for interface `W`.
///
/// # Safety
///
/// `this` is null or a live ACF interface pointer.
pub(crate) unsafe fn query<W: Interface>(this: *mut c_void) -> Option<HostPtr<W>> {
    if this.is_null() {
        return None;
    }
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: a live ACF pointer (the caller's guarantee); `out` receives a counted
    // reference or null.
    let result = unsafe { (unknown_vtbl(this).QueryInterface)(this, &W::IID, &mut out) };
    if result != ACF_OK {
        return None;
    }
    // SAFETY: QueryInterface returned a counted pointer for `W::IID`.
    unsafe { HostPtr::from_owned(out) }
}

/// Writes `value` through a host's out pointer, or reports a null one.
///
/// # Safety
///
/// `out` is null or valid for writing a `T`.
pub(crate) unsafe fn write_out<T>(out: *mut T, value: T) -> AAX_Result {
    if out.is_null() {
        return AAX_ERROR_NULL_ARGUMENT;
    }
    // SAFETY: not null, and valid for the write by the caller's guarantee.
    unsafe { out.write(value) };
    AAX_SUCCESS
}
