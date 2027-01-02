//! The host's interfaces an instance calls: the controller, the automation delegate, the
//! transport and the view container, each behind the newest version the host offers.
//!
//! Each wrapper holds a counted [`HostPtr`], so the object it calls is alive and its
//! vtable is the interface's: the `SAFETY` comments below call that "a live host object"
//! and add what the call itself needs.

use std::ffi::{CString, c_void};

use crate::com::{HostPtr, query};
use crate::string::NovaString;
use crate::sys::{
    AAX_CBoolean, AAX_CFieldIndex, AAX_CSampleRate, AAX_CTypeID, AAX_EStemFormat,
    AAX_IACFAutomationDelegateVtbl, AAX_IACFController_V2Vtbl, AAX_IACFController_V3Vtbl,
    AAX_IACFControllerVtbl, AAX_IACFTransportVtbl, AAX_IACFViewContainerVtbl, AAX_Point,
    AAX_SUCCESS,
};

/// The instance's controller (`AAX_IACFController`), with the later versions when the
/// host has them.
pub(crate) struct Controller {
    v1: HostPtr<AAX_IACFControllerVtbl>,
    v2: Option<HostPtr<AAX_IACFController_V2Vtbl>>,
    v3: Option<HostPtr<AAX_IACFController_V3Vtbl>>,
}

impl Controller {
    /// The controller the host passed to `Initialize`.
    ///
    /// # Safety
    ///
    /// `unknown` is null or a live ACF interface pointer.
    pub(crate) unsafe fn new(unknown: *mut c_void) -> Option<Self> {
        // SAFETY: the caller's guarantee.
        let v1: HostPtr<AAX_IACFControllerVtbl> = unsafe { query(unknown) }?;
        Some(Self {
            v2: v1.query(),
            v3: v1.query(),
            v1,
        })
    }

    pub(crate) fn effect_id(&self) -> Option<String> {
        let mut id = NovaString::new();
        // SAFETY: a live host object; `id` is a live string the host writes through its
        // own vtable during the call.
        let result = unsafe { (self.v1.vtbl().GetEffectID)(self.v1.as_ptr(), id.as_raw()) };
        (result == AAX_SUCCESS).then(|| id.to_string_lossy())
    }

    pub(crate) fn host_name(&self) -> Option<String> {
        let v2 = self.v2.as_ref()?;
        let mut name = NovaString::new();
        // SAFETY: a live host object; `name` is a live string the host writes during the
        // call.
        let result = unsafe { (v2.vtbl().GetHostName)(v2.as_ptr(), name.as_raw()) };
        (result == AAX_SUCCESS).then(|| name.to_string_lossy())
    }

    pub(crate) fn sample_rate(&self) -> Option<f64> {
        let mut rate: AAX_CSampleRate = 0.0;
        // SAFETY: a live host object; `rate` is a local valid for the call.
        let result = unsafe { (self.v1.vtbl().GetSampleRate)(self.v1.as_ptr(), &mut rate) };
        (result == AAX_SUCCESS && rate > 0.0).then_some(f64::from(rate))
    }

    /// The input and output stem formats of the component the host instantiated.
    pub(crate) fn stem_formats(&self) -> (AAX_EStemFormat, AAX_EStemFormat) {
        let (mut input, mut output): (AAX_EStemFormat, AAX_EStemFormat) = (0, 0);
        // A call that fails leaves its format at 0, no stem.
        // SAFETY: a live host object; the out pointers are locals valid for the calls.
        unsafe {
            (self.v1.vtbl().GetInputStemFormat)(self.v1.as_ptr(), &mut input);
            (self.v1.vtbl().GetOutputStemFormat)(self.v1.as_ptr(), &mut output);
        }
        (input, output)
    }

    pub(crate) fn set_latency(&self, samples: u32) -> bool {
        let samples = i32::try_from(samples).unwrap_or(i32::MAX);
        // SAFETY: a live host object, with a value argument.
        unsafe { (self.v1.vtbl().SetSignalLatency)(self.v1.as_ptr(), samples) == AAX_SUCCESS }
    }

    /// Posts `packet` to the data-in port at field `field`; the host delivers it to the
    /// algorithm with the block it belongs to.
    pub(crate) fn post_packet<T: Copy>(&self, field: AAX_CFieldIndex, packet: &T) -> bool {
        // SAFETY: a live host object; the packet is `size_of::<T>()` readable bytes, which
        // the host copies during the call.
        unsafe {
            (self.v1.vtbl().PostPacket)(
                self.v1.as_ptr(),
                field,
                (packet as *const T).cast(),
                std::mem::size_of::<T>() as u32,
            ) == AAX_SUCCESS
        }
    }

    /// Sends the host a notification with `data` as its payload; false when the host
    /// refuses it or has no controller that takes notifications.
    pub(crate) fn send_notification(&self, kind: AAX_CTypeID, data: &[u8]) -> bool {
        let (Some(v2), Ok(size)) = (&self.v2, u32::try_from(data.len())) else {
            return false;
        };
        // SAFETY: a live host object; `data` is `size` readable bytes for the call.
        unsafe {
            (v2.vtbl().SendNotification)(v2.as_ptr(), kind, data.as_ptr().cast(), size)
                == AAX_SUCCESS
        }
    }

    pub(crate) fn is_audiosuite(&self) -> bool {
        let Some(v3) = &self.v3 else {
            return false;
        };
        let mut audiosuite: AAX_CBoolean = 0;
        // SAFETY: a live host object; `audiosuite` is a local valid for the call.
        let result = unsafe { (v3.vtbl().GetIsAudioSuite)(v3.as_ptr(), &mut audiosuite) };
        result == AAX_SUCCESS && audiosuite != 0
    }

    /// The host's transport, which the algorithm reads each block.
    pub(crate) fn transport(&self) -> Option<crate::transport::HostTransport> {
        let v1: HostPtr<AAX_IACFTransportVtbl> = self.v1.query()?;
        Some(crate::transport::HostTransport { v2: v1.query(), v1 })
    }

    pub(crate) fn automation(&self) -> Option<Automation> {
        self.v1.query().map(Automation)
    }
}

/// The automation delegate: the handshake through which the host owns parameter values.
pub(crate) struct Automation(HostPtr<AAX_IACFAutomationDelegateVtbl>);

impl Automation {
    /// Calls `method` with the delegate's vtable, the live delegate and `id` as a
    /// NUL-terminated string that outlives the call. False for an ID with a NUL in it.
    fn call(
        &self,
        id: &str,
        method: impl FnOnce(
            &AAX_IACFAutomationDelegateVtbl,
            *mut c_void,
            *const std::ffi::c_char,
        ) -> i32,
    ) -> bool {
        let Ok(id) = CString::new(id) else {
            return false;
        };
        method(self.0.vtbl(), self.0.as_ptr(), id.as_ptr()) == AAX_SUCCESS
    }

    pub(crate) fn register(&self, id: &str) -> bool {
        // SAFETY: `call`'s guarantee.
        self.call(id, |vtbl, this, id| unsafe {
            (vtbl.RegisterParameter)(this, id)
        })
    }

    pub(crate) fn unregister(&self, id: &str) -> bool {
        // SAFETY: `call`'s guarantee.
        self.call(id, |vtbl, this, id| unsafe {
            (vtbl.UnregisterParameter)(this, id)
        })
    }

    pub(crate) fn touch(&self, id: &str) -> bool {
        // SAFETY: `call`'s guarantee.
        self.call(id, |vtbl, this, id| unsafe {
            (vtbl.PostTouchRequest)(this, id)
        })
    }

    pub(crate) fn release(&self, id: &str) -> bool {
        // SAFETY: `call`'s guarantee.
        self.call(id, |vtbl, this, id| unsafe {
            (vtbl.PostReleaseRequest)(this, id)
        })
    }

    /// Asks the host to set a value; it answers with `UpdateParameterNormalizedValue`.
    pub(crate) fn request_value(&self, id: &str, normalized: f64) -> bool {
        // SAFETY: `call`'s guarantee.
        self.call(id, |vtbl, this, id| unsafe {
            (vtbl.PostSetValueRequest)(this, id, normalized)
        })
    }

    /// Tells the host the value the plug-in now has.
    pub(crate) fn post_current(&self, id: &str, normalized: f64) -> bool {
        // SAFETY: `call`'s guarantee.
        self.call(id, |vtbl, this, id| unsafe {
            (vtbl.PostCurrentValue)(this, id, normalized)
        })
    }
}

/// The GUI's view container: the native parent view and the host's handling of clicks on
/// parameters.
pub(crate) struct ViewContainer(HostPtr<AAX_IACFViewContainerVtbl>);

impl ViewContainer {
    /// # Safety
    ///
    /// `unknown` is null or a live ACF interface pointer.
    pub(crate) unsafe fn new(unknown: *mut c_void) -> Option<Self> {
        // SAFETY: the caller's guarantee.
        unsafe { query(unknown) }.map(Self)
    }

    pub(crate) fn kind(&self) -> i32 {
        // SAFETY: a live host object.
        unsafe { (self.0.vtbl().GetType)(self.0.as_ptr()) }
    }

    pub(crate) fn native_view(&self) -> *mut c_void {
        // SAFETY: a live host object.
        unsafe { (self.0.vtbl().GetPtr)(self.0.as_ptr()) }
    }

    pub(crate) fn modifiers(&self) -> u32 {
        let mut modifiers = 0;
        // A host that can't say leaves it at 0: no modifiers.
        // SAFETY: a live host object; `modifiers` is a local valid for the call.
        unsafe { (self.0.vtbl().GetModifiers)(self.0.as_ptr(), &mut modifiers) };
        modifiers
    }

    pub(crate) fn set_size(&self, width: f32, height: f32) -> bool {
        let mut size = AAX_Point {
            vert: height,
            horz: width,
        };
        // SAFETY: a live host object; `size` is a local the host reads during the call.
        unsafe { (self.0.vtbl().SetViewSize)(self.0.as_ptr(), &mut size) == AAX_SUCCESS }
    }

    /// Hands a click on a parameter's control to the host, which handles the
    /// modifier-clicks Pro Tools gives every control (automation menus, defaults). True
    /// when the host took it.
    pub(crate) fn parameter_mouse_down(&self, id: &str, modifiers: u32) -> bool {
        let Ok(id) = CString::new(id) else {
            return false;
        };
        // SAFETY: a live host object; the ID is NUL-terminated and outlives the call.
        unsafe {
            (self.0.vtbl().HandleParameterMouseDown)(self.0.as_ptr(), id.as_ptr(), modifiers)
                == AAX_SUCCESS
        }
    }

    pub(crate) fn parameter_mouse_up(&self, id: &str, modifiers: u32) -> bool {
        let Ok(id) = CString::new(id) else {
            return false;
        };
        // SAFETY: a live host object; the ID is NUL-terminated and outlives the call.
        unsafe {
            (self.0.vtbl().HandleParameterMouseUp)(self.0.as_ptr(), id.as_ptr(), modifiers)
                == AAX_SUCCESS
        }
    }
}
