//! Key names for hosts that read MIDNAM documents from LV2 plugins (Ardour's
//! `midnam#interface`): the plugin's names as they are now, its key switches on the keys
//! they leave unnamed, as the document `nova_format_runtime::midnam` writes for every
//! format. A plugin whose names change tells the host at its next `run`
//! (`midnam#update`).

use std::ffi::{CString, c_char};
use std::sync::atomic::Ordering;

use nova_format_runtime::midnam::{document, with_keyswitches};
use nova_lv2_sys::ffi::{Handle, MidnamInterface, MidnamUpdate};

use crate::guard;
use crate::instance::Instance;

/// The host's `midnam#update`, kept for the instance's life.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HostMidnam(pub(crate) MidnamUpdate);

// SAFETY: LV2 keeps a feature's data valid for the instance's life, and the extension
// lets `update` be called from `run`, whichever thread that is on.
unsafe impl Send for HostMidnam {}
// SAFETY: as above; the struct is only read.
unsafe impl Sync for HostMidnam {}

/// What `extension_data` answers for the MIDNAM interface.
pub(crate) static INTERFACE: MidnamInterface = MidnamInterface {
    midnam: Some(midnam),
    model: Some(model),
    free: Some(free),
};

/// # Safety
///
/// `handle` must be null or a live handle `instantiate` returned.
unsafe fn instance<'a>(handle: Handle) -> Option<&'a Instance> {
    // SAFETY: the caller's contract.
    unsafe { handle.cast::<Instance>().cast_const().as_ref() }
}

impl Instance {
    /// The model the document names, unique to the instance: hosts keep one document per
    /// model, and two instances may name their keys differently.
    fn midnam_model(&self) -> String {
        format!("{} {}", self.descriptor.name, self.token)
    }

    /// The instance's MIDNAM document; `None` when it names no key.
    pub(crate) fn midnam_document(&self) -> Option<String> {
        let names = self
            .caps
            .note_name
            .as_ref()
            .map_or_else(Vec::new, |names| names.current_names());
        let names = with_keyswitches(names, self.caps.keyswitches);
        (!names.is_empty()).then(|| document(&names, self.descriptor.vendor, &self.midnam_model()))
    }

    /// Tells the host the key names changed, if they did since the last `run` and the
    /// host reads them. `[realtime-safe]`
    pub(crate) fn midnam_changed(&self) {
        if !self.requests.note_names.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Some(HostMidnam(update)) = self.midnam
            && let Some(call) = update.update
        {
            // SAFETY: the host's `midnam#update`, with its own handle, from `run` as the
            // extension allows.
            unsafe { call(update.handle) };
        }
    }
}

/// `text` as a C string the host frees through [`free`]; null for text with a NUL.
fn into_c(text: String) -> *mut c_char {
    CString::new(text).map_or(std::ptr::null_mut(), CString::into_raw)
}

unsafe extern "C" fn midnam(handle: Handle) -> *mut c_char {
    guard("lv2 midnam", std::ptr::null_mut(), || {
        // SAFETY: the host's live handle.
        let Some(instance) = (unsafe { instance(handle) }) else {
            return std::ptr::null_mut();
        };
        instance
            .midnam_document()
            .map_or(std::ptr::null_mut(), into_c)
    })
}

unsafe extern "C" fn model(handle: Handle) -> *mut c_char {
    guard("lv2 midnam model", std::ptr::null_mut(), || {
        // SAFETY: the host's live handle.
        let Some(instance) = (unsafe { instance(handle) }) else {
            return std::ptr::null_mut();
        };
        into_c(instance.midnam_model())
    })
}

unsafe extern "C" fn free(text: *mut c_char) {
    guard("lv2 midnam free", (), || {
        if !text.is_null() {
            // SAFETY: a string `midnam` or `model` made with `CString::into_raw`, which
            // the host hands back once.
            drop(unsafe { CString::from_raw(text) });
        }
    })
}
